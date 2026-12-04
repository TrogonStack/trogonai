//! Running one private web-search worker turn.

use std::num::NonZeroUsize;
use std::time::Duration;

use async_trait::async_trait;
use trogonai_harness_contracts::provider::VerifiedImages;
use trogonai_harness_contracts::provider::{ProviderRequest, RequestOptions, ToolChoice};
use trogonai_harness_gateway::provider_tool_request_body;
use trogonai_harness_gateway::{ChatUrl, HttpStatus, MalformedRequest};
use trogonai_harness_host::CancelToken;
use trogonai_harness_tooling::WEB_SEARCH_SYSTEM_PROMPT;
use trogonai_harness_tooling::web_search_backends::{
    ProviderToolError, ProviderToolInput, UnknownSearchBackend, provider_tools, selected_tool_name,
};
use trogonai_harness_tooling::web_search_contract::{ProviderRequest as SearchRequest, ProviderResponse};
use trogonai_harness_tooling::web_search_normalize::normalize_completion;
use trogonai_harness_types::chat::Message;
use trogonai_harness_types::completion::ProviderCompletion;
use trogonai_harness_types::{Credential, ModelId};

/// Where a worker turn goes and what it is allowed to spend.
///
/// None of the three can be blank here: [`Credential`], [`ModelId`] and [`ChatUrl`] each refuse
/// an empty value at construction, so the state that error names cannot be reached and the
/// error has nowhere to be raised.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkerConfig {
    /// What the request authenticates with.
    pub api_key: Credential,
    /// Which model runs the search turn.
    pub model: ModelId,
    /// Where the turn is sent.
    pub chat_url: ChatUrl,
    /// How many times the transport may ask.
    pub attempts: NonZeroUsize,
}

impl WorkerConfig {
    /// A worker turn asking `model` at `chat_url`, retrying `retry_count` times.
    ///
    /// It is applied here so a transport is never handed a budget of no attempts at all.
    #[must_use]
    pub fn new(api_key: Credential, model: ModelId, chat_url: ChatUrl, retry_count: usize) -> Self {
        Self {
            api_key,
            model,
            chat_url,
            attempts: NonZeroUsize::new(retry_count).unwrap_or(NonZeroUsize::MIN),
        }
    }
}

/// One worker turn, as the transport is handed it.
pub struct WorkerTurn<'turn> {
    /// Where it goes and what it may spend.
    pub config: &'turn WorkerConfig,
    /// The body, already written.
    pub payload: &'turn str,
    /// The provider tool the completion is expected to carry a call to.
    pub expected_tool: &'turn str,
    /// How long the whole turn may take.
    ///
    /// A duration travels instead, because the window opens when the request is sent rather
    /// than when it is described, and because [`trogonai_harness_gateway::run_bounded`] races a
    /// timer future rather than comparing against a clock.
    pub deadline: Duration,
    /// Whether the caller has asked to stop.
    pub cancel: &'turn CancelToken,
}

/// What a worker turn came back as.
#[derive(Debug, Clone, PartialEq)]
pub struct WorkerAnswer {
    /// The status the gateway answered with.
    pub status: HttpStatus,
    /// What the turn produced.
    pub completion: ProviderCompletion,
}

/// Where a worker turn's bytes are sent.
#[async_trait]
pub trait WorkerStream: Send + Sync {
    /// Sends one turn and waits for the gateway to settle it.
    ///
    /// # Errors
    ///
    /// [`trogonai_harness_contracts::ProviderError`] when the gateway refused the turn or
    /// never answered it. The error is what says whether the request may
    /// already have been billed, so it must describe the transport's own
    /// knowledge rather than being flattened to one cause.
    async fn stream(&self, turn: WorkerTurn<'_>) -> Result<WorkerAnswer, trogonai_harness_contracts::ProviderError>;
}

/// Why a search produced no pages.
#[derive(Debug, thiserror::Error)]
pub enum WorkerFailureError {
    /// The caller asked to stop before the turn went out.
    #[error("cancelled before the search went out")]
    Cancelled,
    /// The search cannot be described to the backend it names.
    #[error(transparent)]
    Undescribable(#[from] ProviderToolError),
    /// The turn could not be written as a request body.
    #[error(transparent)]
    Malformed(#[from] MalformedRequest),
    /// The gateway refused the turn or never answered it.
    #[error(transparent)]
    Stream(#[from] trogonai_harness_contracts::ProviderError),
    /// The gateway answered, and its answer was not a completion.
    #[error("the gateway answered the search with HTTP {}", .0.code())]
    Refused(HttpStatus),
    /// The backend has no tool name, so the completion cannot be read.
    #[error(transparent)]
    Unreadable(#[from] UnknownSearchBackend),
}

/// Former name of [`WorkerFailureError`].
pub type WorkerFailure = WorkerFailureError;

/// Runs one search as a private worker turn and reads what came back.
///
/// # Errors
///
/// [`WorkerFailureError`] when the search was stopped, could not be described or
/// written, was refused, or came back unreadable.
pub async fn execute_search_worker(
    worker: &dyn WorkerStream,
    config: &WorkerConfig,
    request: &SearchRequest,
    cancel: &CancelToken,
) -> Result<ProviderResponse, WorkerFailureError> {
    if cancel.is_cancelled() || request.cancel.is_cancelled() {
        return Err(WorkerFailureError::Cancelled);
    }

    let tools = provider_tools(&ProviderToolInput {
        backend: request.backend.clone(),
        allowed_domains: request.allowed_domains.clone(),
        blocked_domains: request.blocked_domains.clone(),
        max_results: request.budget.max_results,
        max_output_tokens: request.budget.max_output_tokens,
        max_output_chars: request.budget.max_output_chars,
    })?;
    let expected_tool = selected_tool_name(&request.backend)?;
    let payload = provider_tool_request_body(&worker_request(config, request), tools)?;

    let answer = worker
        .stream(WorkerTurn {
            config,
            payload: &payload,
            expected_tool,
            deadline: request.budget.timeout,
            cancel,
        })
        .await?;

    if !answer.status.is_ok() {
        return Err(WorkerFailureError::Refused(answer.status));
    }
    Ok(normalize_completion(request, &answer.completion)?)
}

/// The turn a search is asked as.
///
/// The tool choice is `required` because a worker that answers in prose has not searched.
fn worker_request(config: &WorkerConfig, request: &SearchRequest) -> ProviderRequest {
    ProviderRequest {
        model: config.model.clone(),
        messages: vec![
            Message::System {
                content: WEB_SEARCH_SYSTEM_PROMPT.to_owned(),
            },
            Message::User {
                content: request.query.clone(),
                images: Vec::new(),
            },
        ],
        tools: Vec::new(),
        selected_dynamic: Vec::new(),
        tool_choice: ToolChoice::Required,
        options: RequestOptions {
            max_output_tokens: Some(request.budget.max_output_tokens),
            deadline: Some(request.budget.timeout),
            ..RequestOptions::default()
        },
        images: VerifiedImages::default(),
    }
}

#[cfg(test)]
mod tests;
