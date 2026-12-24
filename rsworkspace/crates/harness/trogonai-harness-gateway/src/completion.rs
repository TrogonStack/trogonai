//! Reading one non-streaming completion off the wire.

use serde_json::Value;
use trogonai_harness_types::{ArgumentIntegrity, FinishReason, ProviderCompletion, ToolCall, ToolCallId, ToolName};

use crate::request_shape::parse_error_kind;

/// A provider's refusal settled as its answer rather than as a broken stream.
///
/// Every streamed protocol settles one this way, so a refusal reads the same
/// to the turn loop whichever wire it came over: filtered, not retried, with
/// the provider's reason for the person to read. It carries no tool calls and
/// no replay state, because nothing the model asked for in a refused turn may
/// run or be sent back.
pub(crate) fn declined_turn(
    content: Option<String>,
    generation_id: Option<trogonai_harness_types::GenerationId>,
    usage: trogonai_harness_types::ProviderUsage,
    reason: &str,
) -> ProviderCompletion {
    ProviderCompletion {
        content,
        generation_id,
        usage,
        provider_failure_cause: Some(trogonai_harness_types::ProviderFailureCause::NonRetryable),
        provider_failure_detail: Some(format!("The provider declined this request ({reason}).")),
        finish_reason: Some(FinishReason::ContentFilter),
        ..ProviderCompletion::default()
    }
}

/// Why a response body could not become a completion.
///
/// Naming the fault costs nothing and is the difference between a provider bug that can be
/// reported and one that can only be re-observed. No variant carries payload text: a body that
/// failed to parse is attacker-influenced, and these strings reach logs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum MalformedCompletionError {
    /// The body is not JSON at all.
    #[error("the response body is not JSON ({0})")]
    NotJson(&'static str),
    /// The body parses, but an object in it names the same key twice.
    #[error("the response body repeats an object key")]
    RepeatedKey,
    /// The body is JSON but not an object.
    #[error("the response body is not a JSON object")]
    NotAnObject,
    /// No `choices` array, or one with nothing in it.
    #[error("the response carries no choices")]
    NoChoices,
    /// The first choice is not an object.
    #[error("the first choice is not a JSON object")]
    ChoiceNotAnObject,
    /// The first choice carries no `message` object.
    #[error("the first choice carries no message")]
    NoMessage,
    /// A finish reason outside the vocabulary the gateway defines.
    #[error("the finish reason is not one the gateway defines")]
    UnknownFinishReason,
    /// A tool call whose `id` is an empty string.
    #[error("a tool call carries an empty id")]
    EmptyToolCallId,
    /// A tool call whose `function.name` is an empty string.
    #[error("a tool call names no tool")]
    EmptyToolName,
    /// A tool call whose arguments are not one complete JSON document.
    #[error("a tool call's arguments are not one complete JSON document")]
    MalformedToolArguments,
}

/// The name this type had before it carried the `Error` suffix.
pub type MalformedCompletion = MalformedCompletionError;

/// Decodes the gateway's non-streaming completion body.
///
/// Both are refused here, where the bytes are read.
pub fn parse_completion(body: &str) -> Result<ProviderCompletion, MalformedCompletionError> {
    let root: Value =
        serde_json::from_str(body).map_err(|error| MalformedCompletionError::NotJson(parse_error_kind(&error)))?;
    if !trogonai_harness_types::json::is_strict_document(body) {
        return Err(MalformedCompletionError::RepeatedKey);
    }

    let Value::Object(root) = root else {
        return Err(MalformedCompletionError::NotAnObject);
    };
    let first_choice = root
        .get("choices")
        .and_then(Value::as_array)
        .and_then(|choices| choices.first())
        .ok_or(MalformedCompletionError::NoChoices)?;
    let Value::Object(choice) = first_choice else {
        return Err(MalformedCompletionError::ChoiceNotAnObject);
    };
    let message = choice
        .get("message")
        .and_then(Value::as_object)
        .ok_or(MalformedCompletionError::NoMessage)?;

    let finish_reason = match choice.get("finish_reason").and_then(Value::as_str) {
        Some(raw) if !raw.is_empty() => {
            Some(FinishReason::parse_legacy(raw).ok_or(MalformedCompletionError::UnknownFinishReason)?)
        }
        _ => None,
    };

    let mut tool_calls = Vec::new();
    if let Some(entries) = message.get("tool_calls").and_then(Value::as_array) {
        for entry in entries {
            if let Some(call) = requested_call(entry)? {
                tool_calls.push(call);
            }
        }
    }

    Ok(ProviderCompletion {
        content: message.get("content").and_then(Value::as_str).map(str::to_owned),
        tool_calls,
        finish_reason,
        ..ProviderCompletion::default()
    })
}

/// Reads one `tool_calls` entry, or `Ok(None)` when it is not one.
fn requested_call(entry: &Value) -> Result<Option<ToolCall>, MalformedCompletionError> {
    let Some(entry) = entry.as_object() else {
        return Ok(None);
    };
    let Some(id) = entry.get("id").and_then(Value::as_str) else {
        return Ok(None);
    };
    let Some(function) = entry.get("function").and_then(Value::as_object) else {
        return Ok(None);
    };
    let (Some(name), Some(arguments)) = (
        function.get("name").and_then(Value::as_str),
        function.get("arguments").and_then(Value::as_str),
    ) else {
        return Ok(None);
    };

    if ArgumentIntegrity::classify(arguments) == ArgumentIntegrity::MalformedJson {
        return Err(MalformedCompletionError::MalformedToolArguments);
    }
    let id = ToolCallId::new(id).map_err(|_| MalformedCompletionError::EmptyToolCallId)?;
    let name = ToolName::new(name).map_err(|_| MalformedCompletionError::EmptyToolName)?;
    Ok(Some(ToolCall::local(id, name, arguments.to_owned())))
}

#[cfg(test)]
mod tests;
