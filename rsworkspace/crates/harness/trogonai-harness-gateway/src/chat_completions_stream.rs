//! Owned incremental delivery for configured Chat Completions routes.

use std::time::Duration;

use async_trait::async_trait;
use futures_util::StreamExt;
use trogonai_harness_contracts::provider::{
    Delivery, EventStream, NetworkFailure, NetworkFailureCause, ProviderError, ProviderRequest, RequestData,
    StreamProvider, ToolSelection, VerifiedImages,
};
use trogonai_harness_host::CancelToken;
use trogonai_harness_host::http::{HttpError, HttpTransport};
use trogonai_harness_types::{Credential, Message, ModelId, Role, SessionId};

use crate::chat_stream_types::{ChatStreamError, ConfiguredProviderBundle, ConfiguredStreamTiming, OpenChatStream};
use crate::direct_responses_stream::provider_error_for_failure;
use crate::model_catalog::FailureCategory;

/// A configured route using the same stream contract as built-in providers.
#[derive(Clone)]
pub struct ConfiguredStreamProvider<T> {
    bundle: ConfiguredProviderBundle,
    transport: T,
    credential: Option<Credential>,
    timing: ConfiguredStreamTiming,
    cancel: CancelToken,
    capture: Option<usize>,
}

impl<T> ConfiguredStreamProvider<T> {
    /// Carries one configured binding and its host-owned delivery capabilities.
    #[must_use]
    pub fn new(
        bundle: ConfiguredProviderBundle,
        transport: T,
        credential: Option<Credential>,
        timing: ConfiguredStreamTiming,
    ) -> Self {
        Self {
            bundle,
            transport,
            credential,
            timing,
            cancel: CancelToken::new(),
            capture: None,
        }
    }

    /// Observes the cancellation token owned by the current turn.
    #[must_use]
    pub fn stopped_by(mut self, cancel: CancelToken) -> Self {
        self.cancel = cancel;
        self
    }

    /// Bounds the assistant text retained in the settled completion.
    #[must_use]
    pub fn capturing_at_most(mut self, bytes: usize) -> Self {
        self.capture = Some(bytes);
        self
    }

    /// Names the conversation each turn belongs to, for a provider whose
    /// definition asks for it in a session header.
    #[must_use]
    pub fn in_session(mut self, session: &SessionId) -> Self {
        self.bundle = self.bundle.in_session(session.as_str());
        self
    }
}

/// Re-keys `images` from positions in `messages` to positions among the
/// messages that remain once the system instructions are set aside.
fn images_without_instructions(messages: &[Message], images: &VerifiedImages) -> VerifiedImages {
    let mut rekeyed = VerifiedImages::none();
    let mut position = 0;
    for (index, message) in messages.iter().enumerate() {
        if message.role() == Role::System {
            continue;
        }
        let snapshots = images.for_message(index);
        if !snapshots.is_empty() {
            rekeyed.attach(position, snapshots.to_vec());
        }
        position += 1;
    }
    rekeyed
}

#[async_trait]
impl<T: HttpTransport> StreamProvider for ConfiguredStreamProvider<T> {
    async fn premium_latency_capability(
        &self,
        _model: &ModelId,
        _routing: &trogonai_harness_types::ProviderRouting,
    ) -> Result<trogonai_harness_types::service_tier::PremiumLatencyCapability, ProviderError> {
        Ok(trogonai_harness_types::service_tier::PremiumLatencyCapability::Unsupported)
    }

    async fn stream(&self, request: ProviderRequest) -> Result<EventStream, ProviderError> {
        let images = images_without_instructions(&request.messages, &request.images);
        let (instructions, messages) = request
            .messages
            .into_iter()
            .partition(|message| message.role() == Role::System);
        let input = RequestData {
            model: request.model,
            instructions,
            messages,
            tools: ToolSelection {
                advertised: request.tools,
                selected_dynamic: request.selected_dynamic,
                ..ToolSelection::default()
            },
            tool_choice: request.tool_choice,
            options: request.options,
            images,
        };
        let unknown_outcome = self.bundle.spec.unknown_outcome;
        match self
            .bundle
            .open(
                &self.transport,
                &self.timing,
                &input,
                None,
                self.credential
                    .as_ref()
                    .map(Credential::expose)
                    .filter(|value| !value.is_empty()),
                &self.cancel,
                self.capture,
            )
            .await
            .map_err(|error| unknown_outcome.settle(provider_error(error)))?
        {
            OpenChatStream::Streaming(events) => {
                Ok(unknown_outcome.guard(Box::pin(events.map(|event| event.map_err(provider_error)))))
            }
            OpenChatStream::Refused(failure) => {
                let status = failure.refused_with;
                Err(unknown_outcome.settle_refusal(refused(failure), status))
            }
        }
    }

    async fn models(&self) -> Result<Vec<ModelId>, ProviderError> {
        let credential = self
            .credential
            .as_ref()
            .map(Credential::expose)
            .filter(|value| !value.is_empty());
        let entries = self
            .bundle
            .live_catalog(&self.transport, &self.timing, credential, &self.cancel)
            .await
            .map_err(|failure| {
                let message = format!("could not list models: {}", failure.category.label());
                match failure.category {
                    FailureCategory::Authentication => ProviderError::Unauthorized(message),
                    FailureCategory::Cancellation => ProviderError::Cancelled,
                    FailureCategory::MalformedResponse => ProviderError::Malformed(message),
                    FailureCategory::RateLimited => ProviderError::RateLimited { retry_after: None },
                    _ => ProviderError::Upstream {
                        status: failure.http_status.map_or(502, |status| status.code()),
                        message,
                    },
                }
            })?;
        Ok(entries.into_iter().map(|entry| entry.id).collect())
    }
}

fn provider_error(error: ChatStreamError) -> ProviderError {
    match error {
        ChatStreamError::Cancelled | ChatStreamError::Transport(HttpError::Cancelled) => ProviderError::Cancelled,
        ChatStreamError::InvalidCredential
        | ChatStreamError::MissingCredential
        | ChatStreamError::UnexpectedCredential => ProviderError::Unauthorized(error.to_string()),
        ChatStreamError::TimedOut | ChatStreamError::Transport(HttpError::Timeout) => interrupted(
            "the configured provider did not answer in time".to_owned(),
            Delivery::PossiblySent,
            NetworkFailureCause::TransportInterrupted,
        ),
        ChatStreamError::Transport(HttpError::StreamStalled) => interrupted(
            "the configured provider stream stalled".to_owned(),
            Delivery::PossiblySent,
            NetworkFailureCause::StreamStalled,
        ),
        ChatStreamError::Transport(HttpError::Transport {
            message,
            possibly_delivered,
        }) => interrupted(
            message,
            if possibly_delivered {
                Delivery::PossiblySent
            } else {
                Delivery::DefinitelyUnsent
            },
            NetworkFailureCause::TransportInterrupted,
        ),
        ChatStreamError::Transport(HttpError::InvalidRequest(message)) => ProviderError::BadRequest(message),
        // A body that ends before the protocol's terminal event is a connection
        // that ended early, whether or not its framing was complete: the
        // provider took the request and nothing usable came back. It is the
        // same interruption a dropped connection is, so the provider's
        // `unknown_outcome` setting decides it the same way, rather than the
        // turn ending on it as an unreadable answer.
        error if error.ended_before_finishing() => interrupted(
            error.to_string(),
            Delivery::PossiblySent,
            NetworkFailureCause::TransportInterrupted,
        ),
        ChatStreamError::Protocol(crate::chat_completions_protocol::ChatCompletionsProtocolError::Reducer(_))
        | ChatStreamError::Protocol(crate::chat_completions_protocol::ChatCompletionsProtocolError::Stream(_)) => {
            ProviderError::Malformed(error.to_string())
        }
        ChatStreamError::Protocol(_) => ProviderError::BadRequest(error.to_string()),
        ChatStreamError::AnthropicProtocol(
            crate::anthropic_messages_protocol::AnthropicMessagesProtocolError::Stream(_),
        ) => ProviderError::Malformed(error.to_string()),
        ChatStreamError::AnthropicProtocol(_) => ProviderError::BadRequest(error.to_string()),
        ChatStreamError::ResponsesProtocol(crate::openai_responses_error::OpenaiResponsesProtocolError::Stream(_)) => {
            ProviderError::Malformed(error.to_string())
        }
        ChatStreamError::ResponsesProtocol(_) => ProviderError::BadRequest(error.to_string()),
        ChatStreamError::Failed(failure) => refused(failure),
        ChatStreamError::QuotaExhausted => ProviderError::QuotaExhausted,
    }
}

/// A provider refusal as the turn loop sees it, whether it arrived as the
/// response or inside a stream already open. A retry hint only has somewhere
/// to go on a rate limit.
fn refused(failure: crate::chat_stream_types::ChatStreamFailure) -> ProviderError {
    let retry_after = failure.retry_after_seconds.map(Duration::from_secs);
    let mut error = provider_error_for_failure(failure.kind, failure.detail);
    if let ProviderError::RateLimited { retry_after: hint } = &mut error {
        *hint = retry_after;
    }
    error
}

fn interrupted(message: String, delivery: Delivery, cause: NetworkFailureCause) -> ProviderError {
    ProviderError::Transport {
        message,
        failure: NetworkFailure { cause, delivery },
    }
}

#[cfg(test)]
mod tests;
