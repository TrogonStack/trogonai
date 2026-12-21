//! Model-generated session titles from the first prompt.

pub use crate::constants::DEFAULT_TIMEOUT_MS;
pub use crate::constants::INSTRUCTIONS_TEXT;
pub use crate::constants::MAX_GENERATED_TITLE_BYTES;
use crate::constants::MAX_OUTPUT_TOKENS;
pub use crate::constants::MAX_PROMPT_EXCERPT_BYTES;
use std::time::Duration;

use futures_util::StreamExt;
use trogonai_harness_contracts::provider::{
    AttemptOwner, ProviderError, ProviderRequest, RequestOptions, StreamEvent, StreamProvider, ToolChoice,
    VerifiedImages,
};
use trogonai_harness_host::CancelToken;
use trogonai_harness_types::history::HistoryTurn;
use trogonai_harness_types::{Disposition, Message, ModelId, ProviderFailureCause};

use crate::display_metadata::DisplayMetadata;
use crate::loaded_writable::{LoadedWritableError, LoadedWritableSession};

/// Decides whether a prompt submit should start title generation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Gate {
    /// The setting that enables generated titles is on.
    pub setting_enabled: bool,
    /// The active provider can answer a title-only call.
    pub provider_supports_titles: bool,
    /// No committed history yet and no cached display title.
    pub session_untitled: bool,
    /// Recovery replays resubmit prior user text; they never name a session.
    pub recovery_replay: bool,
    /// A generation attempt is already running.
    pub task_running: bool,
}

/// Returns whether every gate for title generation is open.
#[must_use]
pub const fn should_generate(gate: Gate) -> bool {
    gate.setting_enabled
        && gate.provider_supports_titles
        && gate.session_untitled
        && !gate.recovery_replay
        && !gate.task_running
}

/// Returns the bounded excerpt of the first user prompt used as title source
/// material. Returns `None` when the prompt carries no usable text.
#[must_use]
pub fn prompt_excerpt(first_prompt: &str) -> Option<&str> {
    let trimmed = first_prompt.trim_matches(|c| matches!(c, ' ' | '\t' | '\r' | '\n'));
    if trimmed.is_empty() {
        return None;
    }
    if is_slash_command_only(trimmed) {
        return None;
    }
    if !trimmed.is_char_boundary(trimmed.len()) || trimmed.chars().next().is_none() {
        return None;
    }
    Some(trogonai_harness_text::boundary::prefix_by_bytes(
        trimmed,
        MAX_PROMPT_EXCERPT_BYTES,
    ))
}

fn is_slash_command_only(trimmed: &str) -> bool {
    trimmed.starts_with('/')
        && !trimmed
            .chars()
            .any(|character| matches!(character, ' ' | '\t' | '\r' | '\n'))
}

/// Sanitizes raw model output into an owned title. Returns `None` when nothing
/// usable remains.
pub fn sanitize_generated_title(raw: &str) -> Option<String> {
    let first_line = raw.split('\n').next().unwrap_or(raw);
    let trimmed = first_line.trim_matches(|c| matches!(c, ' ' | '\t' | '\r' | '"' | '\'' | '`'));
    if trimmed.is_empty() {
        return None;
    }
    let bounded = trogonai_harness_text::boundary::prefix_by_bytes(trimmed, MAX_GENERATED_TITLE_BYTES);
    let cleaned: String = bounded
        .chars()
        .filter(|character| !character.is_control() || *character == '\t')
        .collect();
    let cleaned = cleaned.trim_matches(|c| matches!(c, ' ' | '\t' | '"' | '\'' | '`'));
    if cleaned.is_empty() {
        return None;
    }
    Some(cleaned.to_owned())
}

/// Input for one bounded title-only provider call.
pub struct Request<'a> {
    /// Provider serving the title model.
    pub provider: &'a dyn StreamProvider,
    /// Model selected specifically for title generation.
    pub model: ModelId,
    /// Bounded first-prompt excerpt from [`prompt_excerpt`].
    pub prompt_excerpt: &'a str,
    /// Cancellation shared with the caller that owns the attempt.
    pub cancel: &'a CancelToken,
    /// Wall-clock budget advertised to the provider.
    pub timeout: Duration,
}

impl<'a> Request<'a> {
    /// Builds a request with [`DEFAULT_TIMEOUT_MS`].
    #[must_use]
    pub fn new(
        provider: &'a dyn StreamProvider,
        model: ModelId,
        prompt_excerpt: &'a str,
        cancel: &'a CancelToken,
    ) -> Self {
        Self {
            provider,
            model,
            prompt_excerpt,
            cancel,
            timeout: Duration::from_millis(u64::from(DEFAULT_TIMEOUT_MS)),
        }
    }
}

/// Why an attempt left the locally derived title in place.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FailureReason {
    /// The caller's executor refused to spawn the attempt.
    SpawnFailed,
    /// The caller cancelled the attempt.
    Cancelled,
    /// The provider could not be reached or its stream was malformed.
    TransportError,
    /// The provider refused or failed the title request.
    ProviderFailure,
    /// The provider completed without content.
    EmptyContent,
    /// The provider content did not contain a usable title.
    Unsanitizable,
    /// The session was closed before the title could be applied.
    NoActiveSession,
    /// A different session became active before the title could be applied.
    SessionChanged,
    /// The active session cannot be updated.
    NotWritable,
    /// Persisting the generated title failed.
    InstallFailed,
    /// A user-authored title was present when generation completed.
    UserTitlePresent,
}

/// A title generation attempt that did not produce a usable title.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Failure {
    /// Stable failure category.
    pub reason: FailureReason,
    /// Stable provider or transport detail when one exists.
    pub detail: String,
}

impl Failure {
    fn new(reason: FailureReason, detail: impl Into<String>) -> Self {
        Self {
            reason,
            detail: detail.into(),
        }
    }
}

/// Result of one title generation attempt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// Sanitized generated title.
    Generated(String),
    /// The local derived title must remain in place.
    Unavailable(Failure),
}

/// Runs one bounded title-only provider call.
///
/// Title generation deliberately has no usage ledger: this cosmetic side call
/// must not inflate session totals or degrade billing completeness.
pub async fn run(request: Request<'_>) -> Outcome {
    if request.cancel.is_cancelled() {
        return unavailable(FailureReason::Cancelled, "");
    }

    let provider_request = ProviderRequest {
        model: request.model,
        messages: vec![
            Message::system(INSTRUCTIONS_TEXT),
            Message::user(request.prompt_excerpt),
        ],
        tools: Vec::new(),
        selected_dynamic: Vec::new(),
        tool_choice: ToolChoice::None,
        options: RequestOptions {
            max_output_tokens: Some(MAX_OUTPUT_TOKENS),
            deadline: Some(request.timeout),
            retries: AttemptOwner::Transport,
            ..RequestOptions::default()
        },
        images: VerifiedImages::none(),
    };

    let mut stream = match request.provider.stream(provider_request).await {
        Ok(stream) => stream,
        Err(error) => return provider_error(error, request.cancel),
    };
    while let Some(event) = stream.next().await {
        if request.cancel.is_cancelled() {
            return unavailable(FailureReason::Cancelled, "");
        }
        match event {
            Err(error) => return provider_error(error, request.cancel),
            Ok(StreamEvent::Finished(completion)) => {
                if completion.disposition() == Disposition::ProviderFailure {
                    let detail = completion
                        .provider_failure_cause
                        .map(provider_failure_detail)
                        .unwrap_or("provider_failure");
                    return unavailable(FailureReason::ProviderFailure, detail);
                }
                let Some(content) = completion.content.as_deref() else {
                    return unavailable(FailureReason::EmptyContent, "");
                };
                return sanitize_generated_title(content)
                    .map_or_else(|| unavailable(FailureReason::Unsanitizable, ""), Outcome::Generated);
            }
            Ok(
                StreamEvent::Content(_)
                | StreamEvent::Reasoning(_)
                | StreamEvent::ToolCallStarted { .. }
                | StreamEvent::ToolArguments { .. },
            ) => {}
        }
    }
    unavailable(FailureReason::TransportError, "stream_ended_before_completion")
}

fn provider_error(error: ProviderError, cancel: &CancelToken) -> Outcome {
    if cancel.is_cancelled() || matches!(error, ProviderError::Cancelled) {
        return unavailable(FailureReason::Cancelled, "");
    }
    match error {
        ProviderError::QuotaExhausted => unavailable(FailureReason::ProviderFailure, "quota_exhausted"),
        ProviderError::Unauthorized(_) => unavailable(FailureReason::ProviderFailure, "unauthorized"),
        ProviderError::RateLimited { .. } => unavailable(FailureReason::ProviderFailure, "rate_limited"),
        ProviderError::BadRequest(_) => unavailable(FailureReason::ProviderFailure, "bad_request"),
        ProviderError::Upstream { .. } => unavailable(FailureReason::ProviderFailure, "upstream"),
        ProviderError::Transport { .. } => unavailable(FailureReason::TransportError, "transport"),
        ProviderError::OutcomeUnknown(_) => unavailable(FailureReason::TransportError, "outcome_unknown"),
        ProviderError::Malformed(_) => unavailable(FailureReason::TransportError, "malformed"),
        ProviderError::Cancelled => unavailable(FailureReason::Cancelled, ""),
    }
}

const fn provider_failure_detail(cause: ProviderFailureCause) -> &'static str {
    match cause {
        ProviderFailureCause::GatewayStreamTimeout => "gateway_stream_timeout",
        ProviderFailureCause::NonRetryable => "non_retryable",
        ProviderFailureCause::RateLimited => "rate_limited",
        ProviderFailureCause::MalformedAnswer => "malformed_answer",
        ProviderFailureCause::QuotaExhausted => "quota_exhausted",
    }
}

fn unavailable(reason: FailureReason, detail: impl Into<String>) -> Outcome {
    Outcome::Unavailable(Failure::new(reason, detail))
}

/// Installs a generated title only while the session still carries its automatic
/// title. Returns `true` when the generated title was installed.
///
/// # Errors
///
/// Returns [`LoadedWritableError`] when the title cannot be read or persisted.
pub async fn install_generated_title(
    loaded: &mut LoadedWritableSession,
    history: &[HistoryTurn],
    title: &str,
) -> Result<bool, LoadedWritableError> {
    let derived = DisplayMetadata::derive_from_history(history);
    let (persisted, origin) = loaded.conversation_title_metadata().await?;
    if title_blocks_generation(persisted.as_deref(), origin, derived.title()) {
        return Ok(false);
    }
    loaded.rename_generated_conversation(title).await
}

fn title_blocks_generation(
    persisted: Option<&str>,
    origin: Option<crate::session_metadata::TitleOrigin>,
    derived_title: &str,
) -> bool {
    match origin {
        Some(crate::session_metadata::TitleOrigin::Derived) => persisted != Some(derived_title),
        Some(crate::session_metadata::TitleOrigin::Generated | crate::session_metadata::TitleOrigin::User) => true,
        None => persisted.is_some_and(|value| !value.trim().is_empty()),
    }
}

#[cfg(test)]
#[path = "title_generation_tests.rs"]
mod tests;
