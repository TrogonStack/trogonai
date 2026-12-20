//! Shared data for one Responses API request body.

use serde::Serialize;
use serde_json::{Map, Value};
use trogonai_harness_contracts::provider::{DynamicFunctionTool, ProviderOptions, ToolChoice};
use trogonai_harness_contracts::tool::ToolSpec;
use trogonai_harness_types::chat::Message;

use crate::responses_protocol::{
    ReplayLimits, ResponsesInputError, write_input_with_options, write_tool_choice, write_tools,
};
use crate::wire::{ReasoningRequest, to_value};

/// One Responses request before it is encoded.
#[derive(Debug, Clone)]
pub struct ResponsesRequestData<'a> {
    /// Which model is asked.
    pub model: &'a str,
    /// System instructions kept separate from conversation input.
    pub instructions: &'a [Message],
    /// Conversation input, without system rows.
    pub messages: &'a [Message],
    /// Function tools advertised on this turn.
    pub tools: &'a [ToolSpec],
    /// MCP tools this turn selected, advertised beside [`Self::tools`].
    pub selected_dynamic: &'a [DynamicFunctionTool],
    /// How the model must use those tools.
    pub tool_choice: ToolChoice,
    /// Provider-specific knobs.
    pub provider_options: ProviderOptions,
    /// Optional output token ceiling.
    pub max_output_tokens: Option<u32>,
}

/// Why a Responses body could not be written.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ResponsesRequestError {
    /// Direct Codex and Grok routes do not implement the premium Gateway lane.
    #[error("Ultrafast requires the OpenAI Gateway route")]
    PremiumUnavailable,
    /// The model name is empty or carries control bytes.
    #[error("the model name is not valid for a Responses request")]
    InvalidModel,
    /// The input array could not be encoded.
    #[error(transparent)]
    Input(#[from] ResponsesInputError),
}

/// Merges instruction messages into one Responses `instructions` string.
pub fn merge_instructions(instructions: &[Message]) -> String {
    let mut merged = String::new();
    for message in instructions {
        let Message::System { content } = message else {
            continue;
        };
        if content.is_empty() {
            continue;
        }
        if !merged.is_empty() {
            merged.push_str("\n\n");
        }
        merged.push_str(content);
    }
    if merged.is_empty() {
        merged.push_str("You are a helpful assistant.");
    }
    merged
}

fn validate_model(model: &str, max_bytes: usize) -> Result<(), ResponsesRequestError> {
    if model.is_empty() || model.len() > max_bytes {
        return Err(ResponsesRequestError::InvalidModel);
    }
    if model.bytes().any(|byte| byte <= b' ' || byte == 0x7f) {
        return Err(ResponsesRequestError::InvalidModel);
    }
    Ok(())
}

#[derive(Serialize)]
struct TextOptions {
    verbosity: &'static str,
}

/// Writes the shared Responses JSON object every direct provider build starts from.
pub fn write_responses_body(
    request: &ResponsesRequestData<'_>,
    model_limit: usize,
    limits: ReplayLimits,
    grok_style_tool_gate: bool,
    include_max_output_tokens: bool,
) -> Result<String, ResponsesRequestError> {
    if request.provider_options.service_tier.enabled() {
        return Err(ResponsesRequestError::PremiumUnavailable);
    }
    validate_model(request.model, model_limit)?;
    let instructions = merge_instructions(request.instructions);
    let input = write_input_with_options(
        request.messages,
        limits,
        request.provider_options.tool_errors,
        &Default::default(),
    )?;
    let (tools, tool_count) = write_tools(request.tools, request.selected_dynamic);

    let mut body = Map::new();
    body.insert("model".to_owned(), Value::from(request.model));
    body.insert("store".to_owned(), Value::from(false));
    body.insert("stream".to_owned(), Value::from(true));
    body.insert("instructions".to_owned(), Value::from(instructions));
    body.insert("input".to_owned(), input);
    if !grok_style_tool_gate || tool_count > 0 {
        body.insert("tools".to_owned(), tools);
        if let Some(choice) = write_tool_choice(request.tool_choice.clone(), tool_count) {
            body.insert("tool_choice".to_owned(), choice);
            body.insert("parallel_tool_calls".to_owned(), Value::from(true));
        }
    }
    body.insert("include".to_owned(), Value::from(vec!["reasoning.encrypted_content"]));

    body.insert("text".to_owned(), to_value(&TextOptions { verbosity: "low" }));

    if let Some(effort) = &request.provider_options.reasoning {
        let label = effort.as_str();
        let mapped = if label == "minimal" { "low" } else { label };
        body.insert(
            "reasoning".to_owned(),
            to_value(&ReasoningRequest {
                effort: mapped,
                summary: "auto",
            }),
        );
    }

    if request.provider_options.fast {
        body.insert("service_tier".to_owned(), Value::from("priority"));
    }

    if include_max_output_tokens && let Some(limit) = request.max_output_tokens {
        body.insert("max_output_tokens".to_owned(), Value::from(limit));
    }

    Ok(Value::Object(body).to_string())
}

#[cfg(test)]
mod tests;
