//! Anthropic Messages transport for configured providers.

use serde_json::Value;
use trogonai_harness_contracts::provider::RequestData;
use trogonai_harness_host::cancel::CancelToken;
use trogonai_harness_host::http::{HttpRequest, HttpTransport};
use trogonai_harness_types::HttpStatus;
use trogonai_harness_types::provider::{ProviderId, ProviderSelection};

use crate::anthropic_messages_protocol::{
    AnthropicMessagesOptions, AnthropicMessagesProtocolError, EncodedRequest, Options, RefusalFallback, ThinkingMode,
    betas, build_request,
};
use crate::anthropic_messages_reducer::{AnthropicReducer, failure_kind_for_error_type};
use crate::chat_stream_types::{
    ChatStreamError, ChatStreamFailure, ConfiguredAuth, ConfiguredProviderSpec, ConfiguredStreamTiming, OpenChatStream,
    caller_deadline, capped_limits, head_deadline,
};
use crate::refusal::read_refusal;
use crate::stream_decode::{ProtocolReducer, bounded, decode_with};
use crate::stream_failure::{StreamFailureKind, failure_kind, refusal_kind};

mod constants;
use constants::REFUSED_THINKING_NEEDLES;

/// Encodes one request for `spec`, with or without saved thinking.
pub(crate) fn encode(
    spec: &ConfiguredProviderSpec,
    options: &AnthropicMessagesOptions,
    provider_id: ProviderId,
    input: &RequestData,
    replay_thinking: bool,
) -> Result<EncodedRequest, AnthropicMessagesProtocolError> {
    let metadata = spec.model(input.model.as_str());
    let (thinking, refusal_fallback) = model_settings(spec, input);
    build_request(
        input,
        &Options {
            provider: ProviderSelection {
                provider: provider_id,
                model: input.model.clone(),
            },
            supports_vision: metadata.and_then(|metadata| metadata.supports_vision).unwrap_or(false),
            thinking,
            thinking_binding: options.thinking_binding,
            refusal_fallback,
            cache_ttl: options.cache_ttl,
            model_max_tokens: metadata.and_then(|metadata| metadata.max_output_tokens),
            // Tool search came with the models that think adaptively: one that predates it is
            // sent every tool loaded.
            tool_search: thinking == ThinkingMode::Adaptive,
            replay_thinking,
        },
    )
}

/// What the request's model is set to on this provider: how it thinks, and
/// whether a refusal falls back to another model.
fn model_settings(spec: &ConfiguredProviderSpec, input: &RequestData) -> (ThinkingMode, RefusalFallback) {
    spec.model(input.model.as_str())
        .map(|metadata| (metadata.thinking, metadata.refusal_fallback))
        .unwrap_or_default()
}

fn request(
    spec: &ConfiguredProviderSpec,
    options: &AnthropicMessagesOptions,
    body: String,
    betas: &[&'static str],
    credential: Option<&str>,
    session: Option<(&str, &str)>,
) -> HttpRequest {
    let mut http = HttpRequest::post_json(spec.messages_url(), body).header("accept", "text/event-stream");
    if !betas.is_empty() {
        http = http.header("anthropic-beta", betas.join(","));
    }
    if let Some((name, value)) = session {
        http = http.header(name, value);
    }
    authorized(http, spec, options, credential)
}

/// Adds what every request to the API carries: its version, the agent's
/// name, and the credential in the header the provider's definition names.
pub(crate) fn authorized(
    request: HttpRequest,
    spec: &ConfiguredProviderSpec,
    options: &AnthropicMessagesOptions,
    credential: Option<&str>,
) -> HttpRequest {
    let request = request
        .header("anthropic-version", options.version.as_str())
        .header("user-agent", crate::provider::USER_AGENT);
    match (&spec.auth, credential) {
        (ConfiguredAuth::ApiKeyHeader, Some(key)) => request.header("x-api-key", key),
        (ConfiguredAuth::Bearer, Some(token)) => request.header("authorization", format!("Bearer {token}")),
        _ => request,
    }
}

/// Sends one turn and opens its event stream.
///
/// A request that sent saved thinking and was refused over it is sent once
/// more without any: removing thinking is always accepted, and losing it costs
/// less than failing the turn.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn open<T: HttpTransport>(
    transport: &T,
    timing: &ConfiguredStreamTiming,
    spec: &ConfiguredProviderSpec,
    options: &AnthropicMessagesOptions,
    provider_id: ProviderId,
    input: &RequestData,
    payload: Option<&str>,
    credential: Option<&str>,
    session: Option<(&str, &str)>,
    cancel: &CancelToken,
    content_capture_limit: Option<usize>,
) -> Result<OpenChatStream, ChatStreamError> {
    let mut encoded = match payload {
        // A caller-supplied body is sent as given, once. Only the headers it
        // depends on are worked out; nothing is encoded to be thrown away.
        Some(payload) => EncodedRequest {
            body: payload.to_owned(),
            betas: {
                let (thinking, refusal_fallback) = model_settings(spec, input);
                betas(thinking, options.thinking_binding, refusal_fallback)
            },
            carries_thinking: false,
        },
        None => encode(spec, options, provider_id, input, true)?,
    };
    let caller_deadline = caller_deadline(timing, input);
    loop {
        if cancel.is_cancelled() {
            return Err(ChatStreamError::Cancelled);
        }
        // The body is moved into the request: a retry encodes a new one.
        let http = request(
            spec,
            options,
            std::mem::take(&mut encoded.body),
            &encoded.betas,
            credential,
            session,
        );
        let response = bounded(
            timing,
            cancel,
            head_deadline(timing, caller_deadline),
            transport.send(http),
        )
        .await??;
        if response.is_success() {
            let limits = capped_limits(content_capture_limit);
            return Ok(OpenChatStream::Streaming(decode_with(
                response.body,
                ProtocolReducer::Anthropic(AnthropicReducer::new(input, limits)),
                limits,
                cancel.clone(),
                timing.clone(),
                caller_deadline,
                credential,
            )));
        }
        let refusal = read_refusal(timing, cancel, caller_deadline, response).await?;
        if refusal.status.code() == 400
            && encoded.carries_thinking
            && REFUSED_THINKING_NEEDLES
                .iter()
                .any(|needle| refusal.raw.contains(needle))
        {
            encoded = encode(spec, options, provider_id, input, false)?;
            continue;
        }
        // 402 is the API's `billing_error`; a spend cap under 429 is read by
        // the shared quota classifier in `refusal_kind`. An
        // empty balance the API reports as a 400 stays the bad request it says
        // it is: its only mark is prose, which the API says not to match.
        if refusal.status.code() == 402 {
            return Err(ChatStreamError::QuotaExhausted);
        }
        return Ok(OpenChatStream::Refused(ChatStreamFailure {
            kind: anthropic_failure_kind(refusal.status, &refusal.raw),
            refused_with: Some(refusal.status),
            detail: refusal.redacted(credential),
            retry_after_seconds: refusal.retry_after_seconds,
        }));
    }
}

/// The body's own error type decides where it says more than the status: a
/// proxy can relay an overload under a status the shared table does not know.
fn anthropic_failure_kind(status: HttpStatus, body: &str) -> StreamFailureKind {
    match status.code() {
        // The API's own overload status.
        529 => StreamFailureKind::Unavailable,
        404 => StreamFailureKind::InvalidRequest,
        429 => refusal_kind(status, body),
        400 | 401 | 403 | 413 | 500 | 502 | 503 | 504 => failure_kind(status),
        _ => serde_json::from_str::<Value>(body)
            .ok()
            .and_then(|value| {
                value
                    .get("error")?
                    .get("type")?
                    .as_str()
                    .map(failure_kind_for_error_type)
            })
            .unwrap_or(StreamFailureKind::ProviderError),
    }
}
