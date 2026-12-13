//! Configured provider wiring shared by every configured wire protocol, and
//! the OpenAI Chat Completions transport.

use std::sync::Arc;
use std::time::Duration;

use futures_util::StreamExt;
use trogonai_harness_contracts::provider::{RequestData, StreamEvent};
use trogonai_harness_host::cancel::CancelToken;
use trogonai_harness_host::http::{HttpRequest, HttpTransport};
use trogonai_harness_types::provider::{ConfiguredProviderRegistry, ProviderId, ProviderSelection};
use trogonai_harness_types::{ModelId, ProviderReplay};

use crate::anthropic_messages_protocol::AnthropicMessagesOptions;
use crate::capabilities::Capabilities;
use crate::chat_completions_protocol::{
    ChatCompletionsProtocolError, Options, SystemMessages, ToolChoiceMode, build_request, project_replay,
};
use crate::chat_completions_reducer::ChatCompletionsStreamSink;
use crate::model_catalog::{CatalogEntry, CatalogFailureError, CatalogRequest, FailureCategory};
use crate::stream_decode::{bounded, decode_body};
use crate::stream_failure::{StreamFailureKind, refusal_kind};

pub use crate::chat_stream_types::{
    ChatStreamError, ChatStreamFailure, ChatStreamOutcome, ConfiguredAuth, ConfiguredModelMetadata, ConfiguredProtocol,
    ConfiguredProviderBundle, ConfiguredProviderSpec, ConfiguredStreamTiming,
};
use crate::chat_stream_types::{
    OpenChatStream, caller_deadline, capped_limits, chat_authorized, head_deadline, validate_configured_credential,
};
use crate::refusal::{Refusal, read_refusal};

mod constants;
use constants::{QUOTA_WINDOW_SECONDS, SYSTEM_MESSAGE_PLACEMENT_NEEDLE};

/// Builds one configured provider bundle from its definition.
#[must_use]
pub fn bundle(spec: &ConfiguredProviderSpec) -> ConfiguredProviderBundle {
    ConfiguredProviderBundle {
        spec: Arc::new(spec.clone()),
        provider_id: bound_identity(spec),
        session: None,
    }
}

impl ConfiguredProviderBundle {
    /// The provider identity this bundle serves.
    #[must_use]
    pub fn provider_id(&self) -> ProviderId {
        self.provider_id
    }

    /// Returns the underlying spec.
    #[must_use]
    pub fn spec(&self) -> &ConfiguredProviderSpec {
        &self.spec
    }

    /// Names the conversation each turn belongs to.
    ///
    /// The id is sent only to a provider whose definition names a session
    /// header; to any other it is never sent.
    #[must_use]
    pub fn in_session(mut self, session: impl Into<Arc<str>>) -> Self {
        self.session = Some(session.into());
        self
    }

    /// The session header and value a turn carries, when both exist.
    fn session_pair(&self) -> Option<(&str, &str)> {
        Some((self.spec.session_header.as_ref()?.as_str(), self.session.as_deref()?))
    }

    /// Builds one request body in this provider's protocol.
    ///
    /// # Errors
    ///
    /// Returns [`ChatStreamError`] when the request asks for something the
    /// protocol cannot send.
    pub fn build_request(&self, input: &RequestData) -> Result<String, ChatStreamError> {
        match &self.spec.protocol {
            ConfiguredProtocol::OpenaiChatCompletions { tool_choice_mode, .. } => Ok(build_request_with_spec(
                &self.spec,
                *tool_choice_mode,
                self.provider_id,
                input,
            )?),
            ConfiguredProtocol::AnthropicMessages(options) => {
                Ok(crate::anthropic_messages::encode(&self.spec, options, self.provider_id, input, true)?.body)
            }
            ConfiguredProtocol::OpenaiResponses { .. } => Ok(crate::openai_responses::encode(self.provider_id, input)?),
        }
    }

    /// Projects replay for one assistant turn, in the grammar it was saved in.
    pub fn project_replay(
        &self,
        replay: Option<&ProviderReplay>,
        calls: &[trogonai_harness_types::ToolCall],
        text: bool,
        reasoning: bool,
    ) -> Result<Option<ProviderReplay>, ChatCompletionsProtocolError> {
        project_configured_replay(replay, calls, text, reasoning)
    }

    /// Only the Anthropic Messages encoder places cache breakpoints, and it
    /// places them for any model, described or not.
    fn places_cache_breakpoints(&self) -> bool {
        matches!(self.spec.protocol, ConfiguredProtocol::AnthropicMessages(_))
    }

    /// One model's catalog entry. What the protocol can do is stated here,
    /// once, so the catalog and the capability lookup cannot disagree.
    fn catalog_entry(&self, metadata: &ConfiguredModelMetadata) -> Result<CatalogEntry, CatalogFailureError> {
        let mut entry = metadata_entry(metadata)?;
        entry.name = metadata
            .display_name
            .as_deref()
            .and_then(crate::model_catalog::ModelDisplayName::new);
        entry.has_explicit_caching = self.places_cache_breakpoints();
        // The Responses encoder writes no image a person attaches, so no
        // model on it is offered as seeing one, whatever a listing says.
        if matches!(self.spec.protocol, ConfiguredProtocol::OpenaiResponses { .. }) {
            entry.has_vision = false;
        }
        Ok(entry)
    }

    /// Sends one prepared Chat Completions request and consumes its SSE body.
    #[allow(clippy::too_many_arguments)]
    pub async fn stream<T: HttpTransport, S: ChatCompletionsStreamSink + ?Sized>(
        &self,
        transport: &T,
        timing: &ConfiguredStreamTiming,
        input: &RequestData,
        payload: Option<&str>,
        credential: Option<&str>,
        cancel: &CancelToken,
        content_capture_limit: Option<usize>,
        sink: &mut S,
    ) -> Result<ChatStreamOutcome, ChatStreamError> {
        let opened = self
            .open(
                transport,
                timing,
                input,
                payload,
                credential,
                cancel,
                content_capture_limit,
            )
            .await?;
        let mut events = match opened {
            OpenChatStream::Streaming(events) => events,
            OpenChatStream::Refused(failure) => return Ok(ChatStreamOutcome::Failed(failure)),
        };
        while let Some(event) = events.next().await {
            match event? {
                StreamEvent::Content(chunk) => sink.content_delta(&chunk),
                StreamEvent::Reasoning(chunk) => sink.reasoning_delta(&chunk),
                StreamEvent::Finished(completion) => {
                    return Ok(ChatStreamOutcome::Completed(*completion));
                }
                StreamEvent::ToolCallStarted { .. } | StreamEvent::ToolArguments { .. } => {}
            }
        }
        Err(crate::chat_completions_reducer::ReducerError::IncompleteStream.into())
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) async fn open<T: HttpTransport>(
        &self,
        transport: &T,
        timing: &ConfiguredStreamTiming,
        input: &RequestData,
        payload: Option<&str>,
        credential: Option<&str>,
        cancel: &CancelToken,
        content_capture_limit: Option<usize>,
    ) -> Result<OpenChatStream, ChatStreamError> {
        validate_configured_credential(&self.spec.auth, credential)?;
        let identity = self.spec.binding_identity;
        {
            let wait = crate::pacing::reserve(identity, self.spec.min_request_interval, timing.clock.now());
            if !wait.is_zero() {
                bounded(timing, cancel, caller_deadline(timing, input), timing.timer.sleep(wait)).await?;
            }
        }
        let opened = match &self.spec.protocol {
            ConfiguredProtocol::AnthropicMessages(options) => {
                crate::anthropic_messages::open(
                    transport,
                    timing,
                    &self.spec,
                    options,
                    self.provider_id,
                    input,
                    payload,
                    credential,
                    self.session_pair(),
                    cancel,
                    content_capture_limit,
                )
                .await
            }
            ConfiguredProtocol::OpenaiResponses { .. } => {
                crate::openai_responses::open(
                    transport,
                    timing,
                    &self.spec,
                    self.provider_id,
                    input,
                    payload,
                    credential,
                    self.session_pair(),
                    cancel,
                    content_capture_limit,
                )
                .await
            }
            ConfiguredProtocol::OpenaiChatCompletions { .. } => {
                let body = if let Some(payload) = payload {
                    payload.to_owned()
                } else {
                    self.build_request(input)?
                };
                post(
                    transport,
                    timing,
                    &self.spec,
                    &body,
                    credential,
                    self.session_pair(),
                    input,
                    cancel,
                    content_capture_limit,
                )
                .await
            }
        };
        match &opened {
            Ok(OpenChatStream::Streaming(_)) => crate::pacing::accepted(identity),
            Ok(OpenChatStream::Refused(failure))
                if failure.kind == StreamFailureKind::RateLimited && !is_quota_window(failure.retry_after_seconds) =>
            {
                crate::pacing::throttled(
                    identity,
                    timing.clock.now(),
                    failure.retry_after_seconds.map(Duration::from_secs),
                );
            }
            _ => {}
        }
        opened
    }

    /// Loads the configured provider's static model catalog.
    pub fn fetch_catalog(&self, _request: CatalogRequest<'_>) -> Result<Vec<CatalogEntry>, CatalogFailureError> {
        self.spec
            .model_metadata
            .iter()
            .map(|metadata| self.catalog_entry(metadata))
            .collect()
    }

    /// The models this provider serves right now.
    ///
    /// An Anthropic Messages provider, or a chat-completions or Responses
    /// provider whose definition sets `list_models`, is asked for its model
    /// list, unless it
    /// needs a credential and none is given. A model
    /// the provider's own definition describes keeps that description, and a
    /// described model the list does not mention is still offered: the
    /// definition is the person's word and outranks the listing. Any other
    /// protocol answers from its definition alone.
    ///
    /// # Errors
    ///
    /// [`CatalogFailureError`] when the provider refuses, cannot be reached, or
    /// answers with something that is not a model listing.
    pub async fn live_catalog<T: HttpTransport>(
        &self,
        transport: &T,
        timing: &ConfiguredStreamTiming,
        credential: Option<&str>,
        cancel: &CancelToken,
    ) -> Result<Vec<CatalogEntry>, CatalogFailureError> {
        let declared = || {
            self.spec
                .model_metadata
                .iter()
                .map(|metadata| self.catalog_entry(metadata))
                .collect()
        };
        let Some(api) = self.models_api(credential) else {
            return declared();
        };
        let listed = api
            .list(
                transport,
                timing,
                &self.spec,
                credential,
                cancel,
                crate::anthropic_models::Patience::Command,
            )
            .await?;
        let mut entries = Vec::with_capacity(listed.len() + self.spec.model_metadata.len());
        for model in &listed {
            let mut entry = self.catalog_entry(self.spec.model(&model.id).unwrap_or(model))?;
            // A declared row with no name of its own still shows the
            // provider's name for the model.
            if entry.name.is_none() {
                entry.name = model
                    .display_name
                    .as_deref()
                    .and_then(crate::model_catalog::ModelDisplayName::new);
            }
            entries.push(entry);
        }
        for declared in &self.spec.model_metadata {
            if !listed.iter().any(|model| model.id == declared.id) {
                entries.push(self.catalog_entry(declared)?);
            }
        }
        Ok(entries)
    }

    /// What asking this provider about its models takes, when it can be
    /// asked.
    ///
    /// The Messages protocol always has a way to ask; a chat-completions
    /// provider has one only when its definition says the listing exists,
    /// since many OpenAI-compatible servers answer `GET /models` with
    /// nothing useful or not at all. A provider that needs a key and has
    /// none is not asked: the request could only be refused, and nothing
    /// should reach the network on behalf of a credential that is not there.
    fn models_api(&self, credential: Option<&str>) -> Option<ModelsApi<'_>> {
        if !self.lists_models() {
            return None;
        }
        let api = match &self.spec.protocol {
            ConfiguredProtocol::AnthropicMessages(options) => ModelsApi::Messages(options),
            // A Responses provider is listed the way OpenAI lists models,
            // which is the listing the chat-completions route reads.
            ConfiguredProtocol::OpenaiChatCompletions { .. } | ConfiguredProtocol::OpenaiResponses { .. } => {
                ModelsApi::ChatCompletions
            }
        };
        (self.spec.auth == ConfiguredAuth::None || credential.is_some()).then_some(api)
    }

    /// Whether this provider can be asked what it serves: every Messages
    /// provider, and a chat-completions or Responses provider that sets
    /// `list_models`.
    #[must_use]
    pub fn lists_models(&self) -> bool {
        match &self.spec.protocol {
            ConfiguredProtocol::AnthropicMessages(_) => true,
            ConfiguredProtocol::OpenaiChatCompletions { list_models, .. }
            | ConfiguredProtocol::OpenaiResponses { list_models } => *list_models,
        }
    }

    /// Every model this provider's definition describes, as catalog entries.
    #[must_use]
    pub fn described_catalog(&self) -> Vec<CatalogEntry> {
        self.spec
            .model_metadata
            .iter()
            .filter_map(|metadata| self.catalog_entry(metadata).ok())
            .collect()
    }

    /// Asks the provider to describe every model it serves, for a session
    /// that is about to offer a choice of them.
    ///
    /// Empty, and no request, when the protocol has no way to ask or the
    /// provider needs a credential and none is given. The wait is short: this
    /// runs ahead of a session and must not hold one open.
    ///
    /// # Errors
    ///
    /// [`CatalogFailureError`] when the provider refuses, cannot be reached in
    /// time, or answers with something that is not a model listing.
    pub async fn describe_served_models<T: HttpTransport>(
        &self,
        transport: &T,
        timing: &ConfiguredStreamTiming,
        credential: Option<&str>,
        cancel: &CancelToken,
    ) -> Result<Vec<ConfiguredModelMetadata>, CatalogFailureError> {
        let Some(api) = self.models_api(credential) else {
            return Ok(Vec::new());
        };
        api.list(
            transport,
            timing,
            &self.spec,
            credential,
            cancel,
            crate::anthropic_models::Patience::BeforeATurn,
        )
        .await
    }

    /// Asks the provider to describe a model its definition does not.
    ///
    /// `None`, and no request, when the definition already describes the
    /// model, when the protocol has no way to ask, or when the provider needs
    /// a credential and none is given. The definition is the person's word,
    /// so the provider is only asked to fill a gap.
    ///
    /// # Errors
    ///
    /// [`CatalogFailureError`] when the provider refuses, cannot be reached in
    /// time, or answers with something that is not a model description.
    pub async fn describe_model<T: HttpTransport>(
        &self,
        transport: &T,
        timing: &ConfiguredStreamTiming,
        model: &str,
        credential: Option<&str>,
        cancel: &CancelToken,
    ) -> Result<Option<ConfiguredModelMetadata>, CatalogFailureError> {
        if self.spec.model(model).is_some() {
            return Ok(None);
        }
        match self.models_api(credential) {
            None => Ok(None),
            Some(ModelsApi::Messages(options)) => {
                crate::anthropic_models::describe_model(
                    transport, timing, &self.spec, options, model, credential, cancel,
                )
                .await
            }
            Some(ModelsApi::ChatCompletions) => {
                crate::chat_completions_models::describe_model(transport, timing, &self.spec, model, credential, cancel)
                    .await
            }
        }
    }

    /// What `model` can do on this provider. A model the definition does not
    /// describe gets only what the protocol itself provides.
    #[must_use]
    pub fn lookup_capabilities(&self, model: &str) -> Capabilities {
        let Some(metadata) = self.spec.model(model) else {
            return Capabilities::default().with_explicit_caching(self.places_cache_breakpoints());
        };
        #[expect(
            clippy::expect_used,
            reason = "a configured provider definition is refused at load when a model id it declares is not a valid model id"
        )]
        let entry = self.catalog_entry(metadata).expect("validated configured metadata");
        Capabilities::default().merge(Some(&entry.gateway_metadata()))
    }
}

/// How a configured provider is asked what it serves.
enum ModelsApi<'a> {
    /// The Anthropic Models API, paged.
    Messages(&'a AnthropicMessagesOptions),
    /// The OpenAI-compatible `GET /models` listing, which chat-completions
    /// and Responses providers share.
    ChatCompletions,
}

impl ModelsApi<'_> {
    async fn list<T: HttpTransport>(
        &self,
        transport: &T,
        timing: &ConfiguredStreamTiming,
        spec: &ConfiguredProviderSpec,
        credential: Option<&str>,
        cancel: &CancelToken,
        patience: crate::anthropic_models::Patience,
    ) -> Result<Vec<ConfiguredModelMetadata>, CatalogFailureError> {
        match self {
            Self::Messages(options) => {
                crate::anthropic_models::list_models(transport, timing, spec, options, credential, cancel, patience)
                    .await
            }
            Self::ChatCompletions => {
                crate::chat_completions_models::list_models(transport, timing, spec, credential, cancel, patience).await
            }
        }
    }
}

/// Builds one request body with replay authority binding applied.
pub fn build_request_with_spec(
    spec: &ConfiguredProviderSpec,
    tool_choice_mode: ToolChoiceMode,
    provider_id: ProviderId,
    input: &RequestData,
) -> Result<String, ChatCompletionsProtocolError> {
    let supports_vision = spec
        .model_metadata
        .iter()
        .find(|metadata| metadata.id == input.model.as_str())
        .and_then(|metadata| metadata.supports_vision)
        .unwrap_or(false);
    for message in &input.messages {
        if let Some(replay) = message.provider_replay() {
            let source = ProviderSelection {
                provider: provider_id,
                model: input.model.clone(),
            };
            if !replay.matches(&source) {
                break;
            }
        }
    }
    let (fallback_models, system_messages, reasoning_effort) = match &spec.protocol {
        ConfiguredProtocol::OpenaiChatCompletions {
            fallback_models,
            system_messages,
            reasoning_effort,
            ..
        } => (fallback_models.clone(), *system_messages, reasoning_effort.clone()),
        ConfiguredProtocol::AnthropicMessages(_) | ConfiguredProtocol::OpenaiResponses { .. } => {
            (Vec::new(), SystemMessages::default(), None)
        }
    };
    build_request(
        input,
        Options {
            tool_choice_mode,
            system_messages,
            reasoning_effort,
            provider: Some(ProviderSelection {
                provider: provider_id,
                model: input.model.clone(),
            }),
            supports_vision,
            fallback_models,
        },
    )
}

/// Projects a configured provider's saved turn in the grammar it was written
/// in. The document names its own grammar, so no registry is needed here.
///
/// # Errors
///
/// Returns [`ChatCompletionsProtocolError`] when the document is oversized or
/// malformed for its grammar.
pub fn project_configured_replay(
    replay: Option<&ProviderReplay>,
    calls: &[trogonai_harness_types::ToolCall],
    text: bool,
    reasoning: bool,
) -> Result<Option<ProviderReplay>, ChatCompletionsProtocolError> {
    match replay {
        Some(saved) if crate::anthropic_messages_protocol::is_replay(&saved.parts_json) => {
            crate::anthropic_messages_protocol::project_replay(replay, calls, text, reasoning)
        }
        // Responses items carry no tool calls, which are written from the
        // turn's own calls, so the calls kept do not change what is kept.
        Some(saved) if crate::openai_responses::is_replay(&saved.parts_json) => {
            crate::responses_protocol::select_replay_parts(replay, text, reasoning).map_err(|error| match error {
                crate::responses_protocol::ResponsesInputError::ProviderStateTooLarge => {
                    ChatCompletionsProtocolError::ReplayTooLarge
                }
                _ => ChatCompletionsProtocolError::InvalidProviderState,
            })
        }
        _ => project_replay(replay, calls, text, reasoning),
    }
}

#[expect(
    clippy::expect_used,
    reason = "a configured provider definition is refused at load when its id is not a valid provider id, and the registry here binds that same id"
)]
fn bound_identity(spec: &ConfiguredProviderSpec) -> ProviderId {
    struct Registry<'a>(&'a ConfiguredProviderSpec);
    impl ConfiguredProviderRegistry for Registry<'_> {
        fn binding_identity(&self, id: &str) -> Option<[u8; 32]> {
            (id == self.0.id).then_some(self.0.binding_identity)
        }
    }
    ProviderId::parse(&spec.id)
        .expect("validated configured id")
        .bind(&Registry(spec))
        .expect("configured binding")
}

fn metadata_entry(metadata: &ConfiguredModelMetadata) -> Result<CatalogEntry, CatalogFailureError> {
    Ok(CatalogEntry {
        name: None,
        premium_latency: trogonai_harness_types::service_tier::PremiumLatencyCapability::Unknown,
        id: ModelId::new(&metadata.id).map_err(|_| CatalogFailureError {
            category: FailureCategory::MalformedResponse,
            http_status: None,
            retryable: false,
        })?,
        model_type: "language".to_owned(),
        released: 0,
        has_tool_use: metadata.supports_tool_use.unwrap_or(false),
        has_reasoning: !metadata.reasoning_efforts.is_empty(),
        reasoning_efforts: metadata
            .reasoning_efforts
            .iter()
            .filter_map(|effort| effort.parse().ok())
            .collect(),
        supports_fast_mode: false,
        has_vision: metadata.supports_vision.unwrap_or(false),
        has_file_input: false,
        has_web_search: false,
        has_explicit_caching: false,
        has_implicit_caching: false,
        context_window: metadata.context_window.unwrap_or(0),
        max_tokens: metadata.max_output_tokens.unwrap_or(0),
        web_search_price: None,
    })
}

#[allow(clippy::too_many_arguments)]
async fn post<T: HttpTransport>(
    transport: &T,
    timing: &ConfiguredStreamTiming,
    spec: &ConfiguredProviderSpec,
    payload: &str,
    token: Option<&str>,
    session: Option<(&str, &str)>,
    request: &RequestData,
    cancel: &CancelToken,
    content_capture_limit: Option<usize>,
) -> Result<OpenChatStream, ChatStreamError> {
    if cancel.is_cancelled() {
        return Err(ChatStreamError::Cancelled);
    }
    let url = spec.chat_url();
    let mut http = chat_authorized(
        HttpRequest::post_json(url, payload.to_owned()).header("accept", "text/event-stream"),
        token,
    );
    if let Some((name, value)) = session {
        http = http.header(name, value);
    }
    let caller_deadline = caller_deadline(timing, request);
    let response = bounded(
        timing,
        cancel,
        head_deadline(timing, caller_deadline),
        transport.send(http),
    )
    .await??;
    if !response.is_success() {
        let refusal = read_refusal(timing, cancel, caller_deadline, response).await?;
        return Ok(OpenChatStream::Refused(ChatStreamFailure {
            kind: refusal_kind(refusal.status, &refusal.raw),
            refused_with: Some(refusal.status),
            detail: with_setting_hint(spec, &refusal, refusal.redacted(token)),
            retry_after_seconds: refusal.retry_after_seconds,
        }));
    }
    let limits = capped_limits(content_capture_limit);
    Ok(OpenChatStream::Streaming(decode_body(
        response.body,
        request,
        limits,
        cancel.clone(),
        timing.clone(),
        caller_deadline,
        token,
    )?))
}

/// Names the provider setting that fixes a refusal, when one does.
///
/// The refusal reaches a person as the server's own words, which say what it
/// objects to but not which setting of this agent avoids it.
fn with_setting_hint(spec: &ConfiguredProviderSpec, refusal: &Refusal, detail: String) -> String {
    let separate = matches!(
        spec.protocol,
        ConfiguredProtocol::OpenaiChatCompletions {
            system_messages: SystemMessages::Separate,
            ..
        }
    );
    if separate && refusal.status.code() == 400 && refusal.raw.contains(SYSTEM_MESSAGE_PLACEMENT_NEEDLE) {
        format!(
            "{detail} (this server accepts one leading system message: set \"system_messages\": \"single\" on provider \"{}\")",
            spec.id
        )
    } else {
        detail
    }
}

fn is_quota_window(retry_after_seconds: Option<u64>) -> bool {
    retry_after_seconds.is_some_and(|seconds| seconds > QUOTA_WINDOW_SECONDS)
}

#[cfg(test)]
mod tests;
