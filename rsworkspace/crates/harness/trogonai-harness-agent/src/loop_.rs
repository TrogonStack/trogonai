//! Driving one prompt to completion.

use std::rc::Rc;
use std::sync::Arc;

use futures_util::StreamExt;

use trogonai_harness_contracts::{
    AdmittedToolInvocation, ProviderError, ProviderRequest, RequestOptions, StreamEvent, StreamProvider, ToolChoice,
    ToolContext, TurnOutcome, VerifiedImages,
};
use trogonai_harness_tooling::{Dispatcher, OutputLimit};
use trogonai_harness_types::{Message, ModelId, ToolStatus, TurnId, TurnTokens};

/// How many provider turns one prompt may consume.
///
/// A model that keeps calling tools would otherwise loop forever, spending money
/// on every pass. `src/core/agent/` calls this the turn budget.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TurnLimit(usize);

impl TurnLimit {
    /// The default ceiling.
    pub const DEFAULT: Self = Self(64);

    /// Builds a limit, rejecting zero since a prompt needs at least one turn.
    #[must_use]
    pub fn new(turns: usize) -> Self {
        Self(turns.max(1))
    }

    /// The ceiling.
    #[must_use]
    pub fn get(self) -> usize {
        self.0
    }
}

impl Default for TurnLimit {
    fn default() -> Self {
        Self::DEFAULT
    }
}

/// A prompt that could not be completed.
#[derive(Debug, thiserror::Error)]
pub enum AgentError {
    /// The provider failed and the failure was not retryable.
    #[error(transparent)]
    Provider(#[from] ProviderError),
    /// The turn budget ran out with the model still calling tools.
    #[error("exceeded the {0} turn budget without the model finishing")]
    TurnBudgetExhausted(usize),
}

/// Something that happened while running a prompt.
///
/// A caller that wants no progress reporting passes a sink that drops them.
#[derive(Debug, Clone, PartialEq)]
pub enum AgentEvent {
    /// A chunk of response text.
    Content(String),
    /// A chunk of model reasoning.
    Reasoning(String),
    /// A tool call is about to run.
    ToolStarted {
        /// Tool name.
        name: trogonai_harness_types::ToolName,
    },
    /// A tool call finished.
    ToolFinished {
        /// Tool name.
        name: trogonai_harness_types::ToolName,
        /// How it ended.
        status: ToolStatus,
    },
    /// A provider turn completed.
    TurnCompleted {
        /// Which turn, 1-based.
        turn: usize,
    },
}

/// What one prompt produced.
#[derive(Debug, Clone, PartialEq)]
pub struct TurnReport {
    /// The conversation after the prompt, including every tool result.
    pub messages: Vec<Message>,
    /// The model's final text.
    pub content: Option<String>,
    /// Provider turns consumed.
    pub turns: usize,
    /// Tokens across every turn.
    pub tokens: TurnTokens,
}

/// Runs prompts against a provider and a tool dispatcher.
pub struct Agent {
    provider: Arc<dyn StreamProvider>,
    dispatcher: Rc<Dispatcher>,
    model: ModelId,
    limit: TurnLimit,
}

impl Agent {
    /// Builds an agent.
    #[must_use]
    pub fn new(provider: Arc<dyn StreamProvider>, dispatcher: Rc<Dispatcher>, model: ModelId) -> Self {
        Self {
            provider,
            dispatcher,
            model,
            limit: TurnLimit::DEFAULT,
        }
    }

    /// Overrides the turn budget.
    #[must_use]
    pub fn with_turn_limit(mut self, limit: TurnLimit) -> Self {
        self.limit = limit;
        self
    }

    /// Runs the conversation until the model stops calling tools.
    ///
    /// `messages` arrives as the full history and is returned extended, so the
    /// caller persists one value rather than reconciling a delta. `observe` is
    /// called for each event as it happens.
    pub async fn run(
        &self,
        mut messages: Vec<Message>,
        context: &ToolContext,
        mut observe: impl FnMut(AgentEvent),
    ) -> Result<TurnReport, AgentError> {
        let mut tokens = TurnTokens::default();
        let mut last_content = None;

        for turn in 1..=self.limit.get() {
            let request = ProviderRequest {
                model: self.model.clone(),
                messages: messages.clone(),
                tools: self.dispatcher.advertised(&context.host, context.mode),
                selected_dynamic: Vec::new(),
                tool_choice: ToolChoice::Auto,
                options: RequestOptions::default(),
                images: VerifiedImages::none(),
            };

            let mut outcome = self.stream_turn(request, &mut observe).await?;
            for call in &mut outcome.tool_calls {
                if let Some(canonical) = self.dispatcher.registry().canonical_call(call) {
                    *call = canonical;
                }
            }
            observe(AgentEvent::TurnCompleted { turn });

            if let Some(billing) = &outcome.billing {
                tokens = tokens.saturating_add(TurnTokens {
                    input: trogonai_harness_types::TokenCount::Exact(billing.input_tokens),
                    output: trogonai_harness_types::TokenCount::Exact(billing.output_tokens),
                });
            }
            if outcome.content.is_some() {
                last_content = outcome.content.clone();
            }

            messages.push(Message::assistant(outcome.content.clone(), outcome.tool_calls.clone()));

            if !outcome.wants_tool_dispatch() {
                return Ok(TurnReport {
                    messages,
                    content: last_content,
                    turns: turn,
                    tokens,
                });
            }

            // Provider order is intentional: concurrent dispatch would race a write against
            // the read that follows it.
            //
            // Every call gets an answer, including one the provider already ran.
            // Providers reject a history whose assistant message requests a tool
            // nothing responded to, so a provider-executed call replays its own
            // result rather than being dispatched a second time.
            for call in &outcome.tool_calls {
                if let Some(result) = call.provider_result() {
                    messages.push(Message::tool_result(
                        call.id.clone(),
                        call.name.clone(),
                        result,
                        ToolStatus::Success,
                    ));
                    continue;
                }
                observe(AgentEvent::ToolStarted {
                    name: call.name.clone(),
                });
                // The turn this loop runs is what admits the call, as the
                // production turn admits its calls: a host-executed tool, such
                // as a file tool component, refuses a call nothing admitted.
                let invocation = std::num::NonZeroU64::new(call.arguments_json.len() as u64)
                    .zip(std::num::NonZeroU64::new(OutputLimit::DEFAULT.max_bytes as u64))
                    .map(|(input_bytes, max_result_bytes)| AdmittedToolInvocation {
                        turn_id: TurnId::new(u64::try_from(turn).unwrap_or(u64::MAX)),
                        input_bytes,
                        max_result_bytes,
                        deadline: None,
                    });
                let result = self
                    .dispatcher
                    .dispatch_with_invocation(call, context, invocation)
                    .await;
                observe(AgentEvent::ToolFinished {
                    name: call.name.clone(),
                    status: result.status,
                });
                messages.push(Message::tool_result(
                    call.id.clone(),
                    call.name.clone(),
                    result.content,
                    result.status,
                ));
            }
        }

        Err(AgentError::TurnBudgetExhausted(self.limit.get()))
    }

    /// Consumes one provider stream, reporting events as they arrive.
    async fn stream_turn(
        &self,
        request: ProviderRequest,
        observe: &mut impl FnMut(AgentEvent),
    ) -> Result<TurnOutcome, ProviderError> {
        let mut stream = self.provider.stream(request).await?;
        let mut finished = None;

        while let Some(event) = stream.next().await {
            match event? {
                StreamEvent::Content(chunk) => observe(AgentEvent::Content(chunk)),
                StreamEvent::Reasoning(chunk) => observe(AgentEvent::Reasoning(chunk)),
                // Assembly of these into the outcome is the provider's job; the
                // loop only forwards them for progress display.
                StreamEvent::ToolCallStarted { .. } | StreamEvent::ToolArguments { .. } => {}
                StreamEvent::Finished(outcome) => {
                    finished = Some(crate::gateway_step::quota_refused_in_stream(*outcome)?);
                    break;
                }
            }
        }

        // A stream that ends without `Finished` is a truncated response, not a
        // completed empty turn. Treating it as success would silently drop the
        // model's tool calls.
        finished.ok_or_else(|| ProviderError::Malformed("stream ended before the turn completed".into()))
    }
}

impl std::fmt::Debug for Agent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Agent")
            .field("model", &self.model)
            .field("limit", &self.limit)
            .finish_non_exhaustive()
    }
}
