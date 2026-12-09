//! The types one configured provider's streams share, kept below the routes that use them.

use std::sync::Arc;
use std::time::Duration;

use futures_util::Stream;
use trogonai_harness_contracts::provider::{RequestData, StreamEvent};
use trogonai_harness_host::clock::{Clock, Timer};
use trogonai_harness_host::http::{HttpError, HttpRequest};
use trogonai_harness_types::HttpStatus;
use trogonai_harness_types::completion::ProviderCompletion;
use trogonai_harness_types::provider::ProviderId;

use crate::anthropic_messages_protocol::{
    AnthropicMessagesOptions, AnthropicMessagesProtocolError, RefusalFallback, ThinkingMode,
};
use crate::anthropic_messages_reducer::AnthropicReducerError;
use crate::chat_completions_protocol::{ChatCompletionsProtocolError, SystemMessages, ToolChoiceMode};
use crate::chat_completions_reducer::Limits;
use crate::openai_responses_error::OpenaiResponsesProtocolError;
use crate::stream_failure::StreamFailureKind;

/// The events of one open configured stream.
pub(crate) type ChatEventStream = std::pin::Pin<Box<dyn Stream<Item = Result<StreamEvent, ChatStreamError>> + Send>>;

mod constants;
use constants::RESPONSE_HEAD_TIMEOUT;

/// Host time capabilities used by configured requests.
#[derive(Clone)]
pub struct ConfiguredStreamTiming {
    /// Monotonic time for request budgets.
    pub clock: Arc<dyn Clock>,
    /// Host-owned deadline waits.
    pub timer: Arc<dyn Timer>,
}

impl ConfiguredStreamTiming {
    /// Carries the host's time capabilities into a configured stream.
    #[must_use]
    pub fn new(clock: Arc<dyn Clock>, timer: Arc<dyn Timer>) -> Self {
        Self { clock, timer }
    }
}

impl std::fmt::Debug for ConfiguredStreamTiming {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("ConfiguredStreamTiming").finish_non_exhaustive()
    }
}

/// How a configured provider authenticates.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfiguredAuth {
    /// No Authorization header is sent.
    None,
    /// A bearer token is sent when one is available at send time.
    Bearer,
    /// The credential is sent in the `x-api-key` header.
    ApiKeyHeader,
}

/// The wire protocol a configured provider speaks, with the options only
/// that protocol has.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfiguredProtocol {
    /// OpenAI-compatible chat completions.
    OpenaiChatCompletions {
        /// How tool choice is forwarded.
        tool_choice_mode: ToolChoiceMode,
        /// How instructions are laid out as system messages.
        system_messages: SystemMessages,
        /// The `reasoning_effort` every request carries, when one is named.
        reasoning_effort: Option<trogonai_harness_types::EffortName>,
        /// Models a router may answer with, in order, when the selected one
        /// fails. Empty sends no `models` field.
        fallback_models: Vec<trogonai_harness_types::ModelId>,
        /// Whether the provider is asked what it serves at
        /// `GET {base_url}/models`.
        list_models: bool,
    },
    /// The Anthropic Messages API.
    AnthropicMessages(AnthropicMessagesOptions),
    /// The OpenAI Responses API.
    OpenaiResponses {
        /// Whether the provider is asked what it serves at
        /// `GET {base_url}/models`.
        list_models: bool,
    },
}

/// Optional limits and capabilities for one configured model.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ConfiguredModelMetadata {
    /// The model id this row describes.
    pub id: String,
    /// The model context window, when known.
    pub context_window: Option<u32>,
    /// The model output token cap, when known.
    pub max_output_tokens: Option<u32>,
    /// Whether the model supports tool use, when known.
    pub supports_tool_use: Option<bool>,
    /// Whether the model supports vision, when known.
    pub supports_vision: Option<bool>,
    /// The name a person is shown for the model, when one is known.
    pub display_name: Option<String>,
    /// The reasoning effort levels the model accepts, when it names any.
    pub reasoning_efforts: Vec<String>,
    /// How the model is asked to think. Only the Anthropic Messages protocol
    /// reads this.
    pub thinking: ThinkingMode,
    /// Whether a declined request is answered by another model. Only the
    /// Anthropic Messages protocol reads this.
    pub refusal_fallback: RefusalFallback,
}

/// Borrowed configured-provider definition the gateway can encode and stream.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfiguredProviderSpec {
    /// The case-sensitive provider id.
    pub id: String,
    /// The validated API prefix without a trailing slash.
    pub base_url: String,
    /// Which credential slot to resolve at send time.
    pub auth: ConfiguredAuth,
    /// The wire protocol, and its own options.
    pub protocol: ConfiguredProtocol,
    /// An optional reviewer model id.
    pub reviewer_model: Option<String>,
    /// Stable route provenance across credential rotation.
    pub binding_identity: [u8; 32],
    /// Per-model metadata keyed by model id.
    pub model_metadata: Vec<ConfiguredModelMetadata>,
    /// The shortest gap between two requests this process sends to the
    /// provider, when the provider asks for one.
    pub min_request_interval: Option<Duration>,
    /// The header each turn carries the conversation id in, when the
    /// provider asks for one.
    pub session_header: Option<crate::SessionHeader>,
    /// Whether a request the provider may already have served is sent again.
    pub unknown_outcome: crate::UnknownOutcome,
}

impl ConfiguredProviderSpec {
    /// Builds the chat-completions URL from the validated API prefix.
    #[must_use]
    pub fn chat_url(&self) -> String {
        format!("{}/chat/completions", self.base_url)
    }

    /// Builds the Messages URL from the validated API prefix.
    #[must_use]
    pub fn messages_url(&self) -> String {
        format!("{}/messages", self.base_url)
    }

    /// Builds the Responses URL from the validated API prefix.
    #[must_use]
    pub fn responses_url(&self) -> String {
        format!("{}/responses", self.base_url)
    }

    /// Returns metadata for `id`, when present.
    #[must_use]
    pub fn model(&self, id: &str) -> Option<&ConfiguredModelMetadata> {
        self.model_metadata.iter().find(|metadata| metadata.id == id)
    }
}

/// One configured provider's gateway callbacks.
#[derive(Debug, Clone)]
pub struct ConfiguredProviderBundle {
    pub(crate) spec: Arc<ConfiguredProviderSpec>,
    pub(crate) provider_id: ProviderId,
    pub(crate) session: Option<Arc<str>>,
}

/// What a configured Chat Completions stream returned.
#[derive(Debug, Clone, PartialEq)]
#[allow(clippy::large_enum_variant)]
pub enum ChatStreamOutcome {
    /// The provider completed the stream.
    Completed(ProviderCompletion),
    /// The provider refused before or during the stream.
    Failed(ChatStreamFailure),
}

/// A provider-side refusal for one configured Chat Completions turn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatStreamFailure {
    /// How the failure should be classified.
    pub kind: StreamFailureKind,
    /// The status the request was refused with, when it was refused outright
    /// rather than after the stream opened.
    pub refused_with: Option<HttpStatus>,
    /// Provider detail safe to show locally.
    pub detail: String,
    /// Retry-after hint, when the provider sent one.
    pub retry_after_seconds: Option<u64>,
}

/// Why one configured Chat Completions stream could not run.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ChatStreamError {
    /// The request body could not be encoded.
    #[error(transparent)]
    Protocol(#[from] ChatCompletionsProtocolError),
    /// The credential carried control bytes or exceeded the byte limit.
    #[error("configured provider credential is invalid")]
    InvalidCredential,
    /// Bearer auth was configured but no token was available.
    #[error("configured provider credential is missing")]
    MissingCredential,
    /// No-auth was configured but a token was present.
    #[error("unexpected configured provider credential")]
    UnexpectedCredential,
    /// Cancellation was observed before the stream finished.
    #[error("chat completions stream cancelled")]
    Cancelled,
    /// The response head, error body, or caller's turn exceeded its budget.
    #[error("chat completions request timed out")]
    TimedOut,
    /// The HTTP transport failed.
    #[error(transparent)]
    Transport(#[from] HttpError),
    /// An Anthropic Messages request or response could not be encoded or read.
    #[error(transparent)]
    AnthropicProtocol(#[from] AnthropicMessagesProtocolError),
    /// An OpenAI Responses request or response could not be encoded or read.
    #[error(transparent)]
    ResponsesProtocol(#[from] OpenaiResponsesProtocolError),
    /// The provider reported a failure inside a stream it had opened.
    #[error("{}", .0.detail)]
    Failed(ChatStreamFailure),
    /// The account behind the credential has no credit left.
    #[error("configured provider quota is exhausted")]
    QuotaExhausted,
}

impl ChatStreamError {
    /// Whether the body ended before the protocol said the answer was finished.
    ///
    /// Each protocol names this its own way; this is the one place that knows
    /// all three.
    pub(crate) const fn ended_before_finishing(&self) -> bool {
        matches!(
            self,
            Self::Protocol(ChatCompletionsProtocolError::Reducer(
                crate::chat_completions_reducer::ReducerError::IncompleteStream
            )) | Self::AnthropicProtocol(AnthropicMessagesProtocolError::Stream(
                AnthropicReducerError::IncompleteStream
            )) | Self::ResponsesProtocol(OpenaiResponsesProtocolError::Stream(
                crate::responses_reducer::ReducerError::StreamIncomplete
            ))
        )
    }
}

impl From<crate::anthropic_messages_reducer::AnthropicReducerError> for ChatStreamError {
    fn from(error: crate::anthropic_messages_reducer::AnthropicReducerError) -> Self {
        match error {
            AnthropicReducerError::Cancelled => Self::Cancelled,
            AnthropicReducerError::Provider { kind, detail } => Self::Failed(ChatStreamFailure {
                kind,
                refused_with: None,
                detail,
                retry_after_seconds: None,
            }),
            other => Self::AnthropicProtocol(other.into()),
        }
    }
}

impl From<crate::chat_completions_reducer::ReducerError> for ChatStreamError {
    fn from(error: crate::chat_completions_reducer::ReducerError) -> Self {
        match error {
            crate::chat_completions_reducer::ReducerError::Cancelled => Self::Cancelled,
            crate::chat_completions_reducer::ReducerError::Provider { kind, detail } => {
                Self::Failed(ChatStreamFailure {
                    kind,
                    refused_with: None,
                    detail,
                    retry_after_seconds: None,
                })
            }
            other => Self::Protocol(other.into()),
        }
    }
}

pub(crate) enum OpenChatStream {
    Streaming(ChatEventStream),
    Refused(ChatStreamFailure),
}

pub(crate) fn validate_configured_credential(
    auth: &ConfiguredAuth,
    token: Option<&str>,
) -> Result<(), ChatStreamError> {
    if let Some(value) = token {
        if value.len() > 16 * 1024 {
            return Err(ChatStreamError::InvalidCredential);
        }
        if !value.bytes().all(|byte| (0x21..=0x7e).contains(&byte)) {
            return Err(ChatStreamError::InvalidCredential);
        }
    }
    match auth {
        ConfiguredAuth::None if token.is_some() => Err(ChatStreamError::UnexpectedCredential),
        ConfiguredAuth::Bearer | ConfiguredAuth::ApiKeyHeader if token.is_none() => {
            Err(ChatStreamError::MissingCredential)
        }
        _ => Ok(()),
    }
}

/// Adds what every chat-completions request carries: the agent's name, and
/// the bearer credential when there is one.
pub(crate) fn chat_authorized(request: HttpRequest, token: Option<&str>) -> HttpRequest {
    let request = request.header("user-agent", crate::provider::USER_AGENT);
    match token {
        Some(value) => request.header("authorization", format!("Bearer {value}")),
        None => request,
    }
}

/// When the caller's own budget for the turn runs out, if it set one.
pub(crate) fn caller_deadline(timing: &ConfiguredStreamTiming, request: &RequestData) -> Option<Duration> {
    request
        .options
        .deadline
        .map(|budget| timing.clock.elapsed().saturating_add(budget))
}

/// How long a response head may take: the provider's bound, or the caller's
/// deadline when that comes first.
pub(crate) fn head_deadline(timing: &ConfiguredStreamTiming, caller_deadline: Option<Duration>) -> Option<Duration> {
    let bound = timing.clock.elapsed().saturating_add(RESPONSE_HEAD_TIMEOUT);
    Some(caller_deadline.map_or(bound, |deadline| deadline.min(bound)))
}

/// The stream limits for one turn, with the text cap the caller asked for.
pub(crate) fn capped_limits(content_capture_limit: Option<usize>) -> Limits {
    let mut limits = Limits::default();
    if let Some(limit) = content_capture_limit {
        limits.content_bytes = limits.content_bytes.min(limit);
    }
    limits
}
