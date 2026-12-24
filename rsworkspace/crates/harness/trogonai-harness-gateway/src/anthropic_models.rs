//! The Anthropic Models API: which models a provider serves, and what each
//! one can do.

use serde_json::Value;
use trogonai_harness_host::cancel::CancelToken;
use trogonai_harness_host::http::{HttpError, HttpRequest, HttpTransport};
use trogonai_harness_types::HttpStatus;

use crate::anthropic_messages_protocol::{AnthropicMessagesOptions, RefusalFallback, ThinkingMode};
use crate::chat_stream_types::{
    ChatStreamError, ConfiguredModelMetadata, ConfiguredProviderSpec, ConfiguredStreamTiming, head_deadline,
};
use crate::direct_responses_stream::read_error_body;
use crate::model_catalog::{CatalogFailureError, FailureCategory};
use crate::stream_decode::bounded;

mod constants;
pub(crate) use constants::{DESCRIBE_TIMEOUT, MAX_PAGE_BYTES};
use constants::{EFFORT_LEVELS, MAX_PAGES, PAGE_LIMIT, RELEASE_DATE_DIGITS};

/// One page of the listing: its models, and where the next page starts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelsPage {
    /// The models on this page, in the order the API returned them.
    pub models: Vec<ConfiguredModelMetadata>,
    /// The id to ask for models after, when the API says there are more.
    pub next_after: Option<String>,
}

/// Reads one page of `GET /models`.
///
/// # Errors
///
/// [`CatalogFailureError`] when the body is not a model listing.
pub fn parse_models_page(body: &str) -> Result<ModelsPage, CatalogFailureError> {
    let malformed = || CatalogFailureError::new(FailureCategory::MalformedResponse);
    let page: Value = serde_json::from_str(body).map_err(|_| malformed())?;
    let rows = page.get("data").and_then(Value::as_array).ok_or_else(malformed)?;
    let mut models = Vec::with_capacity(rows.len());
    for row in rows {
        let id = row.get("id").and_then(Value::as_str).ok_or_else(malformed)?;
        models.push(metadata_for(id, row));
    }
    let more = page.get("has_more").and_then(Value::as_bool) == Some(true);
    let next_after = more
        .then(|| page.get("last_id").and_then(Value::as_str))
        .flatten()
        .map(str::to_owned);
    Ok(ModelsPage { models, next_after })
}

/// A capability leaf: `{"supported": true}` at the end of `path`.
fn supported(capabilities: Option<&Value>, path: &[&str]) -> Option<bool> {
    let mut node = capabilities?;
    for key in path {
        node = node.get(key)?;
    }
    node.get("supported")?.as_bool()
}

fn metadata_for(id: &str, row: &Value) -> ConfiguredModelMetadata {
    let limit = |name: &str| {
        row.get(name)
            .and_then(Value::as_u64)
            .and_then(|tokens| u32::try_from(tokens).ok())
            .filter(|tokens| *tokens > 0)
    };
    let capabilities = row.get("capabilities");
    let reasoning_efforts = EFFORT_LEVELS
        .into_iter()
        .filter(|level| supported(capabilities, &["effort", level]) == Some(true))
        .map(str::to_owned)
        .collect();
    // A model that says it cannot think adaptively is sent no thinking field.
    // One that says nothing is treated like a current model.
    let thinking = match supported(capabilities, &["thinking", "types", "adaptive"]) {
        Some(false) => ThinkingMode::Omitted,
        Some(true) | None => ThinkingMode::Adaptive,
    };
    ConfiguredModelMetadata {
        id: id.to_owned(),
        context_window: limit("max_input_tokens"),
        max_output_tokens: limit("max_tokens"),
        // Every model this API lists can call tools.
        supports_tool_use: Some(true),
        supports_vision: supported(capabilities, &["image_input"]),
        display_name: row
            .get("display_name")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .map(str::to_owned),
        reasoning_efforts,
        thinking,
        // Only a definition turns this on: a listed model is not a person's
        // consent to be answered by another one.
        refusal_fallback: RefusalFallback::Off,
    }
}

/// How long a question to the provider may take.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Patience {
    /// A person asked for the list and is waiting for it.
    Command,
    /// The answer is a convenience ahead of a session or a turn, which must
    /// not be held open for it.
    BeforeATurn,
}

/// Lists every model the provider serves, following the listing's pages.
///
/// # Errors
///
/// [`CatalogFailureError`] when the provider refuses, cannot be reached, or
/// answers with something that is not a model listing.
pub async fn list_models<T: HttpTransport>(
    transport: &T,
    timing: &ConfiguredStreamTiming,
    spec: &ConfiguredProviderSpec,
    options: &AnthropicMessagesOptions,
    credential: Option<&str>,
    cancel: &CancelToken,
    patience: Patience,
) -> Result<Vec<ConfiguredModelMetadata>, CatalogFailureError> {
    let asking = Asking {
        transport,
        timing,
        spec,
        options: Some(options),
        credential,
        cancel,
    };
    // One bound for the whole listing when it runs ahead of a session:
    // a bound per page would let a long listing hold the session open.
    let before_a_turn = timing.clock.elapsed().saturating_add(DESCRIBE_TIMEOUT);
    let mut models = Vec::new();
    let mut after: Option<String> = None;
    for _ in 0..MAX_PAGES {
        let mut url = format!("{}/models?limit={PAGE_LIMIT}", spec.base_url);
        if let Some(after) = &after {
            // Model ids hold nothing a query string needs escaped, and one
            // that did would only make the provider refuse the page.
            url.push_str("&after_id=");
            url.push_str(after);
        }
        let deadline = match patience {
            Patience::Command => head_deadline(timing, None),
            Patience::BeforeATurn => Some(before_a_turn),
        };
        let body = asking.get(url, deadline).await?;
        let page = parse_models_page(&body)?;
        models.extend(page.models);
        match page.next_after {
            Some(next) => after = Some(next),
            None => return Ok(models),
        }
    }
    Ok(models)
}

/// Asks the provider to describe one model.
///
/// `None` when the provider does not know the model, or when its id could
/// not be put in a URL path as it stands. The wait has its own short bound:
/// this runs ahead of a turn and must not hold one open.
///
/// # Errors
///
/// [`CatalogFailureError`] when the provider refuses, cannot be reached in time,
/// or answers with something that is not a model description.
pub async fn describe_model<T: HttpTransport>(
    transport: &T,
    timing: &ConfiguredStreamTiming,
    spec: &ConfiguredProviderSpec,
    options: &AnthropicMessagesOptions,
    model: &str,
    credential: Option<&str>,
    cancel: &CancelToken,
) -> Result<Option<ConfiguredModelMetadata>, CatalogFailureError> {
    let path_safe = !model.is_empty()
        && model
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'));
    if !path_safe {
        return Ok(None);
    }
    let asking = Asking {
        transport,
        timing,
        spec,
        options: Some(options),
        credential,
        cancel,
    };
    let deadline = Some(timing.clock.elapsed().saturating_add(DESCRIBE_TIMEOUT));
    let url = format!("{}/models/{model}", spec.base_url);
    let body = match asking.get(url, deadline).await {
        Ok(body) => body,
        Err(failure) if failure.http_status.is_some_and(|status| status.code() == 404) => {
            return Ok(None);
        }
        Err(failure) => return Err(failure),
    };
    let row: Value =
        serde_json::from_str(&body).map_err(|_| CatalogFailureError::new(FailureCategory::MalformedResponse))?;
    if !row
        .get("id")
        .and_then(Value::as_str)
        .is_some_and(|id| describes(model, id))
    {
        return Err(CatalogFailureError::new(FailureCategory::MalformedResponse));
    }
    Ok(Some(metadata_for(model, &row)))
}

/// Whether a description of `described` is one of the model `asked` names.
///
/// The API answers an alias with the dated release it points at:
/// `claude-haiku-4-5` is described as `claude-haiku-4-5-20251001`. Any other
/// id is some other model, whose limits and thinking would be wrong here.
fn describes(asked: &str, described: &str) -> bool {
    match described.strip_prefix(asked) {
        Some("") => true,
        Some(rest) => rest
            .strip_prefix('-')
            .is_some_and(|date| date.len() == RELEASE_DATE_DIGITS && date.bytes().all(|byte| byte.is_ascii_digit())),
        None => false,
    }
}

/// Everything one authenticated `GET` to the provider needs.
pub(crate) struct Asking<'a, T> {
    pub(crate) transport: &'a T,
    pub(crate) timing: &'a ConfiguredStreamTiming,
    pub(crate) spec: &'a ConfiguredProviderSpec,
    /// The Messages options, for a Messages provider; `None` asks the way a
    /// chat-completions provider is asked.
    pub(crate) options: Option<&'a AnthropicMessagesOptions>,
    pub(crate) credential: Option<&'a str>,
    pub(crate) cancel: &'a CancelToken,
}

impl<T: HttpTransport> Asking<'_, T> {
    /// The body of a successful answer, read within `deadline`.
    pub(crate) async fn get(
        &self,
        url: String,
        deadline: Option<std::time::Duration>,
    ) -> Result<String, CatalogFailureError> {
        let request = HttpRequest::get(url).header("accept", "application/json");
        let request = match self.options {
            Some(options) => crate::anthropic_messages::authorized(request, self.spec, options, self.credential),
            None => crate::chat_stream_types::chat_authorized(request, self.credential),
        };
        let response = bounded(self.timing, self.cancel, deadline, self.transport.send(request))
            .await
            .map_err(budget_failure)?
            .map_err(transport_failure)?;
        if !response.is_success() {
            return Err(status_failure(HttpStatus::new(response.status)));
        }
        bounded(
            self.timing,
            self.cancel,
            deadline,
            read_error_body(response.body, MAX_PAGE_BYTES),
        )
        .await
        .map_err(budget_failure)
    }
}

fn budget_failure(error: ChatStreamError) -> CatalogFailureError {
    match error {
        ChatStreamError::Cancelled => CatalogFailureError::new(FailureCategory::Cancellation),
        _ => retryable(FailureCategory::Transport),
    }
}

fn transport_failure(error: HttpError) -> CatalogFailureError {
    match error {
        HttpError::Cancelled => CatalogFailureError::new(FailureCategory::Cancellation),
        _ => retryable(FailureCategory::Transport),
    }
}

fn status_failure(status: HttpStatus) -> CatalogFailureError {
    let (category, retry) = match status.code() {
        401 | 403 => (FailureCategory::Authentication, false),
        429 => (FailureCategory::RateLimited, true),
        500..=599 => (FailureCategory::GatewayUnavailable, true),
        _ => (FailureCategory::HttpStatus, false),
    };
    CatalogFailureError {
        category,
        http_status: Some(status),
        retryable: retry,
    }
}

fn retryable(category: FailureCategory) -> CatalogFailureError {
    CatalogFailureError {
        category,
        http_status: None,
        retryable: true,
    }
}

#[cfg(test)]
mod tests;
