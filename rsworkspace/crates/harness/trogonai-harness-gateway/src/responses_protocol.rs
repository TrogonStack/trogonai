//! Writing the OpenAI Responses API input and tool sections.

use serde::Serialize;
use serde_json::{Map, Value};
use trogonai_harness_contracts::provider::{
    DynamicFunctionTool, ResponsesMessages, ResponsesPresentation, ToolChoice, ToolErrorPresentation, VerifiedImages,
};
use trogonai_harness_contracts::schema::{capped_description, capped_schema_descriptions};
use trogonai_harness_contracts::tool::ToolSpec;
use trogonai_harness_types::chat::{ArgumentIntegrity, Message, Provenance, ProviderReplay};
use trogonai_harness_types::provider::ProviderId;
use trogonai_harness_types::{Billing, GatewayTimestamp, ModelId, ProviderUsage};

use crate::tool_call_ids::{ToolCallIdError, ToolCallProjection};
use crate::wire::{TextPart, to_value};

/// Bounds checked while replay and tool state are written.
#[derive(Debug, Clone, Copy)]
pub struct ReplayLimits {
    /// The most tool calls one assistant message may carry.
    pub tool_calls: usize,
    /// The longest tool identity the wire accepts.
    pub tool_identity_bytes: usize,
    /// The largest arguments document one call may carry.
    pub tool_arguments_bytes: usize,
    /// The largest provider replay blob one message may carry.
    pub provider_state_bytes: usize,
}

impl Default for ReplayLimits {
    fn default() -> Self {
        Self {
            tool_calls: 128,
            tool_identity_bytes: 1024,
            tool_arguments_bytes: 4 * 1024 * 1024,
            provider_state_bytes: 4 * 1024 * 1024,
        }
    }
}

/// Why a Responses input array could not be written.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ResponsesInputError {
    /// A tool call id could not be projected for the wire.
    #[error(transparent)]
    ToolCallId(#[from] ToolCallIdError),
    /// A message shape this encoder does not handle yet.
    #[error("message at index {index} is not encodable on this slice")]
    UnsupportedMessage {
        /// Which message stopped encoding.
        index: usize,
    },
    /// Provider replay exceeded the configured byte limit.
    #[error("provider replay exceeds the configured limit")]
    ProviderStateTooLarge,
    /// Provider replay is missing or not shaped for this route.
    #[error("provider replay is not valid for this route")]
    InvalidProviderState,
    /// An assistant message carried too many tool calls.
    #[error("tool call count exceeds the configured limit")]
    ToolCallLimitExceeded,
    /// One tool call's arguments exceeded the configured limit.
    #[error("tool arguments exceed the configured limit")]
    ToolArgumentsTooLarge,
    /// One tool call's arguments are not valid JSON for the wire.
    #[error("tool arguments are not valid JSON for the wire")]
    InvalidToolArguments,
}

/// Phase metadata one assistant replay message may carry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AssistantMessagePhase {
    /// Commentary before the final answer.
    Commentary,
    /// The final answer segment.
    FinalAnswer,
}

/// Keeps only the replay parts one assistant unit needs on a Responses route.
///
/// # Errors
///
/// Returns [`ResponsesInputError::InvalidProviderState`] when the replay came
/// from the gateway route or its parts are not shaped as expected, and
/// [`ResponsesInputError::ProviderStateTooLarge`] when it exceeds the ceiling.
pub fn select_replay_parts(
    replay: Option<&ProviderReplay>,
    include_text: bool,
    include_reasoning: bool,
) -> Result<Option<ProviderReplay>, ResponsesInputError> {
    let Some(source) = replay else {
        return Ok(None);
    };
    if source.source.provider == ProviderId::Gateway {
        return Err(ResponsesInputError::InvalidProviderState);
    }
    if include_text && include_reasoning {
        return Ok(Some(source.clone()));
    }
    if !include_text && !include_reasoning {
        return Ok(None);
    }
    if source.parts_json.len() > ProviderReplay::MAX_BYTES {
        return Err(ResponsesInputError::ProviderStateTooLarge);
    }
    let parsed: Value =
        serde_json::from_str(&source.parts_json).map_err(|_| ResponsesInputError::InvalidProviderState)?;
    let Value::Array(parts) = parsed else {
        return Err(ResponsesInputError::InvalidProviderState);
    };
    let selected: Vec<Value> = parts
        .iter()
        .filter_map(|part| {
            let keep = replay_part_kept(part, include_text, include_reasoning).ok()?;
            keep.then(|| part.clone())
        })
        .collect();
    if selected.is_empty() {
        return Ok(None);
    }
    if selected.len() == parts.len() {
        return Ok(Some(source.clone()));
    }
    Ok(Some(ProviderReplay {
        source: source.source.clone(),
        parts_json: serde_json::to_string(&selected).map_err(|_| ResponsesInputError::InvalidProviderState)?,
    }))
}

fn replay_part_kept(part: &Value, include_text: bool, include_reasoning: bool) -> Result<bool, ResponsesInputError> {
    let Value::Object(object) = part else {
        return Err(ResponsesInputError::InvalidProviderState);
    };
    let Some(Value::String(kind)) = object.get("type") else {
        return Err(ResponsesInputError::InvalidProviderState);
    };
    Ok(match kind.as_str() {
        "message" => include_text,
        "function_call_id" => true,
        "reasoning" => include_reasoning,
        _ => return Err(ResponsesInputError::InvalidProviderState),
    })
}

/// Builds exact subscription metrics from a provider-neutral usage projection.
#[must_use]
pub fn build_subscription_billing(
    provider: ProviderId,
    model: &str,
    created_at_ms: i64,
    usage: &ProviderUsage,
) -> Option<Billing> {
    if provider == ProviderId::Gateway || created_at_ms < 0 {
        return None;
    }
    let input_tokens = usage.input_tokens?;
    let output_tokens = usage.output_tokens?;
    let qualified = format!("{}/{}", provider_label(&provider), model);
    Some(Billing {
        created_at: GatewayTimestamp::from_millis(created_at_ms),
        model: ModelId::new(&qualified).unwrap_or(const { ModelId::from_static("unknown/unknown") }),
        total_cost: 0.0,
        input_tokens,
        output_tokens,
        cache_read_tokens: bounded_u64_counter(usage.cache_read_tokens, input_tokens, 0),
        cache_write_tokens: bounded_u64_counter(usage.cache_write_tokens, input_tokens, 0),
        reasoning_tokens: bounded_opt_counter(usage.reasoning_tokens, output_tokens),
        billable_web_search_calls: 0,
    })
}

fn provider_label(provider: &ProviderId) -> &str {
    provider.label()
}

fn bounded_u64_counter(value: Option<u64>, parent_total: u64, fallback: u64) -> u64 {
    let Some(count) = value else {
        return fallback;
    };
    if count > parent_total { fallback } else { count }
}

fn bounded_opt_counter(value: Option<u64>, parent_total: u64) -> Option<u64> {
    let count = value?;
    if count > parent_total { None } else { Some(count) }
}

/// Checks one assistant message against replay and tool limits before encoding.
pub fn validate_replay_message(message: &Message, limits: ReplayLimits) -> Result<(), ResponsesInputError> {
    let Message::Assistant {
        tool_calls,
        provider_replay,
        ..
    } = message
    else {
        return Ok(());
    };
    if let Some(replay) = provider_replay
        && replay.parts_json.len() > limits.provider_state_bytes
    {
        return Err(ResponsesInputError::ProviderStateTooLarge);
    }
    if tool_calls.len() > limits.tool_calls {
        return Err(ResponsesInputError::ToolCallLimitExceeded);
    }
    for call in tool_calls {
        if call.id.as_str().is_empty()
            || call.id.as_str().len() > limits.tool_identity_bytes
            || call.name.as_str().is_empty()
            || call.name.as_str().len() > limits.tool_identity_bytes
        {
            return Err(ResponsesInputError::ToolCallLimitExceeded);
        }
        if call.arguments_json.len() > limits.tool_arguments_bytes {
            return Err(ResponsesInputError::ToolArgumentsTooLarge);
        }
        if !matches!(call.provenance, Provenance::ProviderExecuted { .. })
            && call.argument_integrity() != ArgumentIntegrity::Valid
        {
            return Err(ResponsesInputError::InvalidToolArguments);
        }
    }
    Ok(())
}

/// Writes the Responses `input` array for one turn.
///
/// System messages are omitted here because Responses carries instructions
/// separately. Configured routes also supply verified prompt images.
///
/// # Errors
///
/// Returns [`ResponsesInputError`] when tool ids cannot be projected or a
/// message uses a shape this encoder cannot write.
pub(crate) fn write_input_with_options(
    messages: &[Message],
    limits: ReplayLimits,
    tool_errors: ToolErrorPresentation,
    images: &VerifiedImages,
) -> Result<Value, ResponsesInputError> {
    write_presented_input(
        messages,
        limits,
        tool_errors,
        images,
        ResponsesPresentation::default(),
        &Default::default(),
    )
}

/// Write the same validated history with the configured route's presentation.
pub(crate) fn write_presented_input(
    messages: &[Message],
    limits: ReplayLimits,
    tool_errors: ToolErrorPresentation,
    images: &VerifiedImages,
    presentation: ResponsesPresentation,
    statuses: &trogonai_harness_types::context_projection::ProjectedStatuses,
) -> Result<Value, ResponsesInputError> {
    let explicit = presentation.messages == ResponsesMessages::Explicit;
    for index in images.message_indexes() {
        if !matches!(messages.get(index), Some(Message::User { .. })) {
            return Err(ResponsesInputError::UnsupportedMessage { index });
        }
    }
    let projection = ToolCallProjection::new(messages)?;
    let mut items = Vec::new();
    for (index, message) in messages.iter().enumerate() {
        if matches!(message, Message::Assistant { .. }) {
            validate_replay_message(message, limits)?;
        }
        match message {
            Message::ExternalObservation { observation } => {
                let text = observation
                    .render()
                    .map_err(|_| ResponsesInputError::UnsupportedMessage { index })?;
                items.push(to_value(&RoleContent {
                    kind: explicit.then_some("message"),
                    role: "user",
                    content: [TextPart {
                        kind: "input_text",
                        text: &text,
                    }],
                }));
            }
            Message::ContextNote { .. } | Message::ContextSnapshot { .. } => {
                return Err(ResponsesInputError::UnsupportedMessage { index });
            }
            Message::System { .. } => {}
            Message::User {
                content,
                images: attachments,
            } => {
                let snapshots = images.for_message(index);
                if !attachments.is_empty() && snapshots.is_empty() {
                    return Err(ResponsesInputError::UnsupportedMessage { index });
                }
                if presentation.developer_status
                    && attachments.is_empty()
                    && snapshots.is_empty()
                    && let Some(text) = statuses.text_at(index, content)
                {
                    items.push(to_value(&RoleContent {
                        kind: explicit.then_some("message"),
                        role: "developer",
                        content: [TextPart {
                            kind: "input_text",
                            text,
                        }],
                    }));
                    continue;
                }
                let mut parts = Vec::new();
                if !content.is_empty() {
                    parts.push(to_value(&TextPart {
                        kind: "input_text",
                        text: content,
                    }));
                }
                parts.extend(snapshots.iter().map(|image| {
                    image_part(
                        image.media_type(),
                        &trogonai_harness_text::base64::encode(image.bytes()),
                        !explicit,
                    )
                }));
                items.push(to_value(&RoleContent {
                    kind: explicit.then_some("message"),
                    role: "user",
                    content: parts,
                }));
            }
            Message::Assistant { .. } => {
                write_assistant_input(&mut items, message, &projection, limits, index, presentation)?;
            }
            Message::ToolResult {
                tool_call_id,
                tool_name,
                content,
                status,
                memory,
                ..
            } => {
                let text = crate::tool_result::projected_text(*status, content, tool_errors);
                let images = memory
                    .as_ref()
                    .filter(|_| !crate::tool_result::is_denied(*status, content))
                    .map_or(&[][..], |memory| memory.images());
                let output = if images.is_empty() {
                    Value::String(text)
                } else {
                    let mut parts = Vec::with_capacity(images.len() + usize::from(!text.is_empty()));
                    if !text.is_empty() {
                        parts.push(to_value(&TextPart {
                            kind: "input_text",
                            text: &text,
                        }));
                    }
                    parts.extend(
                        images
                            .iter()
                            .map(|image| image_part(&image.mime_type, &image.data, true)),
                    );
                    Value::Array(parts)
                };
                items.push(to_value(&FunctionCallOutput {
                    kind: "function_call_output",
                    call_id: projection.resolve(tool_call_id.as_str()),
                    output,
                }));
                let _ = tool_name;
            }
            Message::PermissionFeedback { .. } => {
                return Err(ResponsesInputError::UnsupportedMessage { index });
            }
        }
    }
    Ok(Value::Array(items))
}

fn write_assistant_input(
    items: &mut Vec<Value>,
    message: &Message,
    projection: &ToolCallProjection,
    limits: ReplayLimits,
    index: usize,
    presentation: ResponsesPresentation,
) -> Result<(), ResponsesInputError> {
    let Message::Assistant {
        content,
        provider_replay,
        tool_calls,
        ..
    } = message
    else {
        return Err(ResponsesInputError::UnsupportedMessage { index });
    };
    let content = content.as_deref().unwrap_or_default();
    let mut item_ids = std::collections::BTreeMap::new();
    let mut legacy_phase: Option<AssistantMessagePhase> = None;
    let mut span_end: Option<usize> = None;
    if let Some(replay) = provider_replay {
        let parsed: Value =
            serde_json::from_str(&replay.parts_json).map_err(|_| ResponsesInputError::InvalidProviderState)?;
        let Value::Array(parts) = parsed else {
            return Err(ResponsesInputError::InvalidProviderState);
        };
        for part in parts {
            let Value::Object(ref object) = part else {
                return Err(ResponsesInputError::InvalidProviderState);
            };
            let Some(Value::String(kind)) = object.get("type") else {
                return Err(ResponsesInputError::InvalidProviderState);
            };
            if kind == "function_call_id" {
                if presentation.replay_item_ids {
                    let call = replay_identity(object, "call_id", limits)?;
                    let id = replay_identity(object, "id", limits)?;
                    if item_ids.len() >= limits.tool_calls || item_ids.insert(call.to_owned(), id.to_owned()).is_some()
                    {
                        return Err(ResponsesInputError::InvalidProviderState);
                    }
                }
                continue;
            }
            if kind == "message" {
                let phase = assistant_message_phase(object)?;
                if object.contains_key("offset") || object.contains_key("length") {
                    if legacy_phase.is_some() {
                        return Err(ResponsesInputError::InvalidProviderState);
                    }
                    let offset = replay_index(object, "offset").ok_or(ResponsesInputError::InvalidProviderState)?;
                    let length = replay_index(object, "length").ok_or(ResponsesInputError::InvalidProviderState)?;
                    if offset > content.len() || length == 0 || length > content.len() - offset {
                        return Err(ResponsesInputError::InvalidProviderState);
                    }
                    let text = content
                        .get(offset..offset + length)
                        .ok_or(ResponsesInputError::InvalidProviderState)?;
                    if let Some(end) = span_end {
                        if content.get(end..offset) != Some(ProviderReplay::MESSAGE_SEPARATOR) {
                            return Err(ResponsesInputError::InvalidProviderState);
                        }
                    } else if offset != 0 {
                        return Err(ResponsesInputError::InvalidProviderState);
                    }
                    let id = if presentation.replay_item_ids && object.contains_key("id") {
                        Some(replay_identity(object, "id", limits)?)
                    } else {
                        None
                    };
                    items.push(assistant_text_message(text, phase, id, presentation.messages));
                    span_end = Some(offset + length);
                } else {
                    if span_end.is_some() || phase.is_none() {
                        return Err(ResponsesInputError::InvalidProviderState);
                    }
                    if let Some(prior) = legacy_phase
                        && Some(prior) != phase
                    {
                        return Err(ResponsesInputError::InvalidProviderState);
                    }
                    legacy_phase = phase;
                }
                continue;
            }
            if kind != "reasoning" {
                return Err(ResponsesInputError::InvalidProviderState);
            }
            items.push(part);
        }
    }
    if let Some(end) = span_end {
        let tail = &content[end..];
        if !ProviderReplay::MESSAGE_SEPARATOR.starts_with(tail) {
            return Err(ResponsesInputError::InvalidProviderState);
        }
    } else if !content.is_empty() {
        items.push(assistant_text_message(
            content,
            legacy_phase,
            None,
            presentation.messages,
        ));
    }
    if tool_calls.len() > limits.tool_calls {
        return Err(ResponsesInputError::UnsupportedMessage { index });
    }
    for call in tool_calls {
        if call.name.as_str().len() > limits.tool_identity_bytes
            || call.id.as_str().len() > limits.tool_identity_bytes
            || call.arguments_json.len() > limits.tool_arguments_bytes
        {
            return Err(ResponsesInputError::UnsupportedMessage { index });
        }
        let id = item_ids.get(call.id.as_str()).map(String::as_str);
        items.push(to_value(&FunctionCall {
            kind: "function_call",
            id,
            status: id.map(|_| "completed"),
            call_id: projection.resolve(call.id.as_str()),
            name: call.name.as_str(),
            arguments: &call.arguments_json,
        }));
    }
    Ok(())
}

fn replay_identity<'a>(
    object: &'a Map<String, Value>,
    key: &str,
    limits: ReplayLimits,
) -> Result<&'a str, ResponsesInputError> {
    object
        .get(key)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty() && s.len() <= limits.tool_identity_bytes)
        .ok_or(ResponsesInputError::InvalidProviderState)
}

fn replay_index(object: &Map<String, Value>, name: &str) -> Option<usize> {
    let value = object.get(name)?;
    value.as_u64()?.try_into().ok()
}

fn assistant_message_phase(object: &Map<String, Value>) -> Result<Option<AssistantMessagePhase>, ResponsesInputError> {
    let Some(raw) = object.get("phase") else {
        return Ok(None);
    };
    if raw.is_null() {
        return Ok(None);
    }
    let Some(label) = raw.as_str() else {
        return Err(ResponsesInputError::InvalidProviderState);
    };
    Ok(Some(match label {
        "commentary" => AssistantMessagePhase::Commentary,
        "final_answer" => AssistantMessagePhase::FinalAnswer,
        _ => return Err(ResponsesInputError::InvalidProviderState),
    }))
}

fn assistant_text_message(
    content: &str,
    phase: Option<AssistantMessagePhase>,
    id: Option<&str>,
    messages: ResponsesMessages,
) -> Value {
    to_value(&AssistantMessage {
        kind: "message",
        role: "assistant",
        id,
        status: (messages == ResponsesMessages::Standard).then_some("completed"),
        content: [OutputText {
            kind: "output_text",
            text: content,
            annotations: [],
        }],
        phase: phase.map(|phase| match phase {
            AssistantMessagePhase::Commentary => "commentary",
            AssistantMessagePhase::FinalAnswer => "final_answer",
        }),
    })
}

/// One conversation item: a role and the parts it said.
#[derive(Serialize)]
struct RoleContent<C: Serialize> {
    #[serde(rename = "type", skip_serializing_if = "Option::is_none")]
    kind: Option<&'static str>,
    role: &'static str,
    content: C,
}

#[derive(Serialize)]
struct InputImage {
    #[serde(rename = "type")]
    kind: &'static str,
    image_url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    detail: Option<&'static str>,
}

fn image_part(media_type: &str, data: &str, include_detail: bool) -> Value {
    to_value(&InputImage {
        kind: "input_image",
        image_url: format!("data:{media_type};base64,{data}"),
        detail: include_detail.then_some("auto"),
    })
}

#[derive(Serialize)]
struct FunctionCallOutput<'a> {
    #[serde(rename = "type")]
    kind: &'static str,
    call_id: &'a str,
    output: Value,
}

#[derive(Serialize)]
struct FunctionCall<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    id: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    status: Option<&'static str>,
    #[serde(rename = "type")]
    kind: &'static str,
    call_id: &'a str,
    name: &'a str,
    arguments: &'a str,
}

/// A completed assistant message, with the phase the provider reported when it reported one.
#[derive(Serialize)]
struct AssistantMessage<'a> {
    #[serde(rename = "type")]
    kind: &'static str,
    role: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    id: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    status: Option<&'static str>,
    content: [OutputText<'a>; 1],
    #[serde(skip_serializing_if = "Option::is_none")]
    phase: Option<&'static str>,
}

#[derive(Serialize)]
struct OutputText<'a> {
    #[serde(rename = "type")]
    kind: &'static str,
    text: &'a str,
    annotations: [Value; 0],
}

#[derive(Serialize)]
struct NamedFunction<'a> {
    #[serde(rename = "type")]
    kind: &'static str,
    name: &'a str,
}

fn write_function_tool(tool: &ToolSpec) -> Value {
    let mut object = Map::new();
    object.insert("type".to_owned(), Value::from("function"));
    object.insert("name".to_owned(), Value::from(tool.name.as_str()));
    if !tool.description.is_empty() {
        object.insert(
            "description".to_owned(),
            Value::from(capped_description(&tool.description)),
        );
    }
    object.insert(
        "parameters".to_owned(),
        capped_schema_descriptions(&tool.input_schema).into_owned(),
    );
    object.insert("strict".to_owned(), Value::from(false));
    Value::Object(object)
}

fn contains_name(names: &[&str], expected: &str) -> bool {
    names.contains(&expected)
}

/// Writes the Responses `tools` array for one tool selection.
///
/// Returns how many tools were written.
pub fn write_tools(tools: &[ToolSpec], selected_dynamic: &[DynamicFunctionTool]) -> (Value, usize) {
    let mut written = Vec::new();
    let mut seen = Vec::new();
    for tool in tools {
        let name = tool.name.as_str();
        if contains_name(&seen, name) {
            continue;
        }
        seen.push(name);
        written.push(write_function_tool(tool));
    }
    for tool in selected_dynamic {
        let name = tool.name.as_str();
        if contains_name(&seen, name) {
            continue;
        }
        seen.push(name);
        written.push(write_dynamic_function_tool(tool));
    }
    (Value::Array(written.clone()), written.len())
}

/// Writes one MCP tool whose schema arrived as JSON rather than as a
/// [`ToolSpec`].
///
/// The wire shape is the one [`write_function_tool`] writes, because the provider reads both
/// alike.
fn write_dynamic_function_tool(tool: &DynamicFunctionTool) -> Value {
    let mut object = Map::new();
    object.insert("type".to_owned(), Value::from("function"));
    object.insert("name".to_owned(), Value::from(tool.name.as_str()));
    if !tool.description.is_empty() {
        object.insert(
            "description".to_owned(),
            Value::from(capped_description(&tool.description)),
        );
    }
    object.insert(
        "parameters".to_owned(),
        capped_schema_descriptions(&tool.input_schema).into_owned(),
    );
    object.insert("strict".to_owned(), Value::from(false));
    Value::Object(object)
}

/// Writes the Responses `tool_choice` field when at least one tool is present.
pub fn write_tool_choice(tool_choice: ToolChoice, tool_count: usize) -> Option<Value> {
    if tool_count == 0 {
        return None;
    }
    Some(match tool_choice {
        ToolChoice::Required => Value::from("required"),
        ToolChoice::None => Value::from("none"),
        ToolChoice::Auto => Value::from("auto"),
        ToolChoice::Named(name) => to_value(&NamedFunction {
            kind: "function",
            name: name.as_str(),
        }),
    })
}

#[cfg(test)]
mod tests;
