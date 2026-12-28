//! OpenAI Chat Completions request encoding and replay projection.

use std::borrow::Cow;

use serde::Serialize;
use serde_json::{Map, Value};
use trogonai_harness_contracts::provider::{
    RequestData, ToolChoice, ToolDescriptions, ToolErrorPresentation, ToolSelection,
};
use trogonai_harness_contracts::schema::{capped_description, capped_schema_descriptions};
use trogonai_harness_contracts::tool::ToolSpec;
use trogonai_harness_host::cancel::CancelToken;
use trogonai_harness_types::chat::{ArgumentIntegrity, Message, Provenance, ProviderReplay, Role, ToolCall};
use trogonai_harness_types::project_provider_replay;

use crate::chat_completions_reducer::{ConsumeStreamError, ReducerError, consume_stream};
use crate::sse::SseSource;
use crate::tool_call_ids::{ToolCallIdError, ToolCallProjection};
use crate::wire::{TextPart, to_value};

pub use crate::chat_completions_reducer::{ChatCompletionsStreamSink, Limits};

mod constants;
pub(crate) use constants::{ASSOCIATION_FIELD, MAX_SELECTED_TOOLS};
use constants::{MAX_HISTORY_ARGUMENTS_BYTES, MAX_JSON_DEPTH, MAX_MODEL_BYTES, MAX_NAME_BYTES, REASONING_FIELDS};

/// How tool choice is forwarded to the upstream API.
///
/// Mirrors `configured_provider.ToolChoiceMode`; kept here so `trogonai-harness-gateway` does
/// not depend on `trogonai-harness-config`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ToolChoiceMode {
    /// Omit tool choice from the request.
    #[default]
    Omit,
    /// Send tool choice through.
    Send,
}

/// How the request's instructions are laid out as system messages.
///
/// Mirrors `configured_provider.SystemMessages`; kept here so `trogonai-harness-gateway` does
/// not depend on `trogonai-harness-config`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SystemMessages {
    /// One system message per instruction, in order.
    #[default]
    Separate,
    /// Every instruction in one leading system message, separated by a blank
    /// line. Some chat templates, such as Qwen's, refuse any system message
    /// that is not the first message.
    Single,
}

/// Options applied while one Chat Completions body is built.
#[derive(Debug, Clone, Default)]
pub struct Options {
    /// Whether tool choice is forwarded on the wire.
    pub tool_choice_mode: ToolChoiceMode,
    /// How instructions are laid out as system messages.
    pub system_messages: SystemMessages,
    /// The `reasoning_effort` every request carries, when the provider names one.
    pub reasoning_effort: Option<trogonai_harness_types::EffortName>,
    /// The configured authority binding, when replay projection applies.
    pub provider: Option<trogonai_harness_types::provider::ProviderSelection>,
    /// Whether this configured route accepts inline image content parts.
    pub supports_vision: bool,
    /// Models a router may fall back to, in order, after the requested one.
    pub fallback_models: Vec<trogonai_harness_types::ModelId>,
}

/// Why one Chat Completions protocol operation failed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ChatCompletionsProtocolError {
    /// A message shape is not valid for this route.
    #[error("invalid provider prompt")]
    InvalidProviderPrompt,
    /// The model id failed validation.
    #[error("invalid model")]
    InvalidModel,
    /// A provider option this route does not support was requested.
    #[error("unsupported provider option")]
    UnsupportedProviderOption,
    /// Vision input is not supported on this route.
    #[error("unsupported vision")]
    UnsupportedVision,
    /// Structured response formats are not supported on this route.
    #[error("unsupported response format")]
    UnsupportedResponseFormat,
    /// Provider replay cannot be sent without route authority.
    #[error("unsupported replay")]
    UnsupportedReplay,
    /// Provider replay is missing or malformed.
    #[error("invalid provider state")]
    InvalidProviderState,
    /// Provider replay exceeded the byte limit.
    #[error("replay too large")]
    ReplayTooLarge,
    /// A tool call carries provenance this route cannot replay.
    #[error("unsupported tool provenance")]
    UnsupportedToolProvenance,
    /// The output token limit is zero or invalid.
    #[error("invalid output limit")]
    InvalidOutputLimit,
    /// Tool selection is ambiguous or inconsistent.
    #[error("invalid tool selection")]
    InvalidToolSelection,
    /// A dynamic tool schema failed validation.
    #[error("invalid tool schema")]
    InvalidToolSchema,
    /// A tool call id could not be projected for the wire.
    #[error("invalid tool call id")]
    InvalidToolCallId,
    /// A tool name failed validation.
    #[error("invalid tool name")]
    InvalidToolName,
    /// Tool arguments are not valid JSON for the wire.
    #[error("invalid tool arguments")]
    InvalidToolArguments,
    /// Tool history is not paired correctly.
    #[error("invalid tool history")]
    InvalidToolHistory,
    /// Required tool choice was requested with no tools.
    #[error("required tool missing")]
    RequiredToolMissing,
    /// JSON nesting exceeded the limit.
    #[error("json too deep")]
    JsonTooDeep,
    /// Too many tools were selected for one request.
    #[error("too many tools")]
    TooManyTools,
    /// Tool arguments exceeded the history byte limit.
    #[error("arguments too large")]
    ArgumentsTooLarge,
    /// A tool call id could not be projected.
    #[error(transparent)]
    ToolCallId(#[from] ToolCallIdError),
    /// The SSE reducer rejected the stream.
    #[error(transparent)]
    Reducer(#[from] ReducerError),
    /// The SSE consumer failed before reduction finished.
    #[error(transparent)]
    Stream(#[from] ConsumeStreamError),
}

#[derive(Debug, Clone)]
pub(crate) enum FunctionSchema {
    Builtin(serde_json::Value),
    Dynamic(Value),
}

#[derive(Debug, Clone)]
pub(crate) struct Function {
    pub(crate) name: String,
    pub(crate) description: String,
    pub(crate) schema: FunctionSchema,
}

impl Function {
    pub(crate) fn description(&self, policy: ToolDescriptions) -> Cow<'_, str> {
        if policy == ToolDescriptions::Complete && matches!(self.schema, FunctionSchema::Builtin(_)) {
            return Cow::Borrowed(&self.description);
        }
        capped_description(&self.description)
    }

    pub(crate) fn parameters(&self, policy: ToolDescriptions) -> Cow<'_, Value> {
        match &self.schema {
            FunctionSchema::Builtin(schema) if policy == ToolDescriptions::Complete => Cow::Borrowed(schema),
            FunctionSchema::Builtin(schema) | FunctionSchema::Dynamic(schema) => capped_schema_descriptions(schema),
        }
    }
}

#[derive(Debug, Default)]
struct SchemaBudget {
    nodes: usize,
    string_bytes: usize,
}

impl SchemaBudget {
    const fn new() -> Self {
        Self {
            nodes: 16 * 1024,
            string_bytes: 1024 * 1024,
        }
    }

    fn consume_string(&mut self, text: &str) -> Result<(), ChatCompletionsProtocolError> {
        if text.len() > self.string_bytes || !text.is_ascii() {
            return Err(ChatCompletionsProtocolError::InvalidToolSchema);
        }
        self.string_bytes -= text.len();
        Ok(())
    }
}

/// Normalizes and masks `credential` inside a provider error body.
#[must_use]
pub fn redact_error_detail(raw: &str, credential: &str) -> String {
    if raw.len() > 64 * 1024 || credential.len() > 16 * 1024 {
        return "Provider error details exceeded the local limit".to_owned();
    }
    if check_json_depth(raw).is_err() {
        return "Provider error details exceeded the nesting limit".to_owned();
    }
    let trimmed = raw.trim_matches(|c| matches!(c, ' ' | '\t' | '\r' | '\n'));
    let json_shaped = !trimmed.is_empty() && matches!(trimmed.as_bytes().first(), Some(b'{') | Some(b'[') | Some(b'"'));
    let parsed = match serde_json::from_str::<Value>(raw) {
        Ok(value) => Some(value),
        Err(_) if json_shaped => {
            return "Provider error details could not be decoded".to_owned();
        }
        Err(_) => None,
    };
    let detail = if let Some(value) = parsed {
        serde_json::to_string(&value).unwrap_or_else(|_| raw.to_owned())
    } else {
        raw.to_owned()
    };
    if detail.len() > 64 * 1024 {
        return "Provider error details exceeded the local limit".to_owned();
    }
    let encoded = serde_json::to_string(credential).unwrap_or_default();
    let mut masked = detail;
    if encoded.len() >= 2 {
        mask_error_bytes(&mut masked, &encoded[1..encoded.len() - 1]);
    }
    mask_error_bytes(&mut masked, credential);
    masked
}

fn mask_error_bytes(detail: &mut String, value: &str) {
    if value.is_empty() {
        return;
    }
    let mut start = 0;
    while let Some(index) = detail[start..].find(value) {
        let absolute = start + index;
        detail.replace_range(absolute..absolute + value.len(), &"*".repeat(value.len()));
        start = absolute + value.len();
    }
}

/// Keeps replay only when every associated call is still present and reasoning is wanted.
pub fn project_replay(
    replay: Option<&ProviderReplay>,
    calls: &[trogonai_harness_types::ToolCall],
    _text: bool,
    reasoning: bool,
) -> Result<Option<ProviderReplay>, ChatCompletionsProtocolError> {
    let Some(value) = replay else {
        return Ok(None);
    };
    if !reasoning {
        return Ok(None);
    }
    let parsed = parse_replay(&value.parts_json)?;
    if replay_calls_match(&parsed, calls) {
        Ok(Some(value.clone()))
    } else {
        Ok(None)
    }
}

/// Builds one Chat Completions request body.
pub fn build_request(input: &RequestData, options: Options) -> Result<String, ChatCompletionsProtocolError> {
    // Chat completions has no field for either of these.
    if input.options.provider.reasoning.is_some() || input.options.provider.prompt_caching {
        return Err(ChatCompletionsProtocolError::UnsupportedProviderOption);
    }
    validate_request(input, options.supports_vision)?;
    let projected = if let Some(source) = options.provider.as_ref() {
        project_provider_replay(&input.messages, source)
    } else {
        if input.messages.iter().any(|message| message.provider_replay().is_some()) {
            return Err(ChatCompletionsProtocolError::UnsupportedReplay);
        }
        None
    };
    let messages = projected.as_deref().unwrap_or(&input.messages);
    validate_history(messages)?;
    // A route that can say `tool_choice: "none"` keeps the tool list on a
    // last-word step, so the prefix a provider caches is not edited. A route
    // that cannot say it still drops the tools, the only way it has to turn
    // tool use off.
    let says_none = options.tool_choice_mode == ToolChoiceMode::Send && input.tool_choice == ToolChoice::None;
    let advertised_choice = if says_none {
        &ToolChoice::Auto
    } else {
        &input.tool_choice
    };
    let functions = select_functions(&input.tools, advertised_choice)?;
    let projection = ToolCallProjection::new(messages).map_err(map_tool_call_id_error)?;
    let combined;
    let instructions = match options.system_messages {
        SystemMessages::Separate => input.instructions.as_slice(),
        SystemMessages::Single => {
            combined = combine_instructions(&input.instructions);
            combined.as_slice()
        }
    };
    let mut request = to_value(&ChatRequest {
        model: input.model.as_str(),
        stream: true,
        stream_options: StreamOptions { include_usage: true },
        messages: write_messages(
            instructions,
            messages,
            &projection,
            &input.images,
            options.supports_vision,
            input.options.provider.tool_errors,
        )?,
    });
    if !functions.is_empty() {
        request["tools"] = Value::Array(
            functions
                .iter()
                .map(|function| write_tool(function, input.options.provider.tool_descriptions))
                .collect(),
        );
        if options.tool_choice_mode == ToolChoiceMode::Send {
            request["tool_choice"] = Value::from(tool_choice_label(&input.tool_choice));
        }
        if let Some(parallel) = input.options.provider.parallel_tool_calls {
            request["parallel_tool_calls"] = Value::Bool(parallel);
        }
    }
    if let Some(limit) = input.options.max_output_tokens {
        request["max_tokens"] = Value::from(limit);
    }
    if let Some(effort) = &options.reasoning_effort {
        // The provider's own word, sent as configured. Some models only take
        // function tools at a particular effort on this endpoint, such as
        // `none` for OpenAI models that otherwise want the Responses API.
        request["reasoning_effort"] = Value::from(effort.as_str());
    }
    if !options.fallback_models.is_empty() {
        // Routers that accept a fallback list read it as the whole order to
        // try, so the selected model leads it and is not listed twice.
        let order = std::iter::once(input.model.as_str()).chain(
            options
                .fallback_models
                .iter()
                .map(trogonai_harness_types::ModelId::as_str)
                .filter(|model| *model != input.model.as_str()),
        );
        request["models"] = Value::Array(order.map(Value::from).collect());
    }
    serde_json::to_string(&request).map_err(|_| ChatCompletionsProtocolError::InvalidToolSchema)
}

/// The fields every request starts from; the optional ones follow as the options ask for them.
#[derive(Serialize)]
struct ChatRequest<'a> {
    model: &'a str,
    stream: bool,
    stream_options: StreamOptions,
    messages: Value,
}

#[derive(Serialize)]
struct StreamOptions {
    include_usage: bool,
}

/// Reads one Chat Completions SSE body into a completion.
pub fn consume_stream_wrapper<S: SseSource>(
    source: &mut S,
    request: &RequestData,
    limits: Limits,
    sink: &mut dyn ChatCompletionsStreamSink,
    cancel: &CancelToken,
) -> Result<trogonai_harness_types::ProviderCompletion, ChatCompletionsProtocolError> {
    consume_stream(source, request, limits, sink, cancel).map_err(Into::into)
}

/// Refuses what no configured protocol can send. What only one protocol
/// refuses is that protocol's to check.
pub(crate) fn validate_request(
    request: &RequestData,
    supports_vision: bool,
) -> Result<(), ChatCompletionsProtocolError> {
    request
        .validate_prompt()
        .map_err(|_| ChatCompletionsProtocolError::InvalidProviderPrompt)?;
    validate_model_id(request.model.as_str())?;
    let options = &request.options;
    if options.provider.service_tier.enabled()
        || options.provider.fast
        || !options.provider.routing.is_gateway_default()
    {
        return Err(ChatCompletionsProtocolError::UnsupportedProviderOption);
    }
    if options.response_format.is_some() {
        return Err(ChatCompletionsProtocolError::UnsupportedResponseFormat);
    }
    if (!request.images.is_empty()
        || request.options.vision != trogonai_harness_contracts::provider::VisionMode::Unavailable)
        && !supports_vision
    {
        return Err(ChatCompletionsProtocolError::UnsupportedVision);
    }
    if options.max_output_tokens == Some(0) {
        return Err(ChatCompletionsProtocolError::InvalidOutputLimit);
    }
    for message in &request.messages {
        if matches!(message, Message::User { images, .. } if !images.is_empty()) && !supports_vision {
            return Err(ChatCompletionsProtocolError::UnsupportedVision);
        }
        if message.provider_replay().is_some() && message.role() != Role::Assistant {
            return Err(ChatCompletionsProtocolError::InvalidProviderState);
        }
        if message.role() != Role::Assistant && !message.tool_calls().is_empty() {
            return Err(ChatCompletionsProtocolError::InvalidToolHistory);
        }
        if message.role() != Role::Tool && message.tool_call_id().is_some() {
            return Err(ChatCompletionsProtocolError::InvalidToolHistory);
        }
        if message.role() != Role::Assistant && message.content().is_none() {
            return Err(ChatCompletionsProtocolError::InvalidProviderPrompt);
        }
        if message.role() == Role::Assistant
            && message.content().is_none()
            && message.tool_calls().is_empty()
            && message.provider_replay().is_none()
        {
            return Err(ChatCompletionsProtocolError::InvalidProviderPrompt);
        }
    }
    Ok(())
}

fn validate_model_id(id: &str) -> Result<(), ChatCompletionsProtocolError> {
    if id.len() > MAX_MODEL_BYTES || id.is_empty() || !id.is_ascii() {
        return Err(ChatCompletionsProtocolError::InvalidModel);
    }
    if id.trim_matches(|c| matches!(c, ' ' | '\t' | '\r' | '\n')).len() != id.len() {
        return Err(ChatCompletionsProtocolError::InvalidModel);
    }
    for byte in id.bytes() {
        if byte < 0x20 || byte == 0x7f {
            return Err(ChatCompletionsProtocolError::InvalidModel);
        }
    }
    Ok(())
}

pub(crate) fn validate_history(messages: &[Message]) -> Result<(), ChatCompletionsProtocolError> {
    validate_history_with_imports(messages, &[])
}

/// Responses transcripts can carry detached historical calls. Only the
/// explicit import may cross a call boundary without an answer. Every
/// result must still answer a pending call with matching identity.
pub(crate) fn validate_history_with_imports(
    messages: &[Message],
    imports: &[trogonai_harness_types::ToolCallId],
) -> Result<(), ChatCompletionsProtocolError> {
    let mut detached = std::collections::HashMap::new();
    for id in imports {
        detached.insert(id.as_str(), false);
    }
    let mut pending: std::collections::HashMap<&str, &str> = std::collections::HashMap::new();
    for message in messages {
        if message.role() == Role::Tool {
            let id = message
                .tool_call_id()
                .ok_or(ChatCompletionsProtocolError::InvalidToolCallId)?
                .as_str();
            let name = pending
                .remove(id)
                .ok_or(ChatCompletionsProtocolError::InvalidToolHistory)?;
            if let Message::ToolResult { tool_name, .. } = message
                && tool_name.as_str() != name
            {
                return Err(ChatCompletionsProtocolError::InvalidToolHistory);
            }
            continue;
        }
        if pending.keys().any(|id| !detached.contains_key(id)) {
            return Err(ChatCompletionsProtocolError::InvalidToolHistory);
        }
        let calls = message.tool_calls();
        if calls.is_empty() {
            pending.clear();
        }
        if calls.len().saturating_add(pending.len()) > MAX_SELECTED_TOOLS {
            return Err(ChatCompletionsProtocolError::TooManyTools);
        }
        for call in calls {
            if !matches!(call.provenance, Provenance::Local) || call.provider_result().is_some() {
                return Err(ChatCompletionsProtocolError::UnsupportedToolProvenance);
            }
            if call.id.as_str().is_empty() {
                return Err(ChatCompletionsProtocolError::InvalidToolCallId);
            }
            validate_name(call.name.as_str())?;
            let arguments = replayed_arguments(call);
            if arguments.len() > MAX_HISTORY_ARGUMENTS_BYTES {
                return Err(ChatCompletionsProtocolError::ArgumentsTooLarge);
            }
            validate_arguments(arguments)?;
            if let Some(seen) = detached.get_mut(call.id.as_str())
                && std::mem::replace(seen, true)
            {
                return Err(ChatCompletionsProtocolError::InvalidToolHistory);
            }
            if pending.insert(call.id.as_str(), call.name.as_str()).is_some() {
                return Err(ChatCompletionsProtocolError::InvalidToolHistory);
            }
        }
    }
    if pending.keys().any(|id| !detached.contains_key(id)) {
        return Err(ChatCompletionsProtocolError::InvalidToolHistory);
    }
    Ok(())
}

pub(crate) fn replayed_arguments(call: &ToolCall) -> &str {
    if call.argument_integrity() == ArgumentIntegrity::Valid {
        &call.arguments_json
    } else {
        "{}"
    }
}

fn parse_replay(raw: &str) -> Result<Map<String, Value>, ChatCompletionsProtocolError> {
    if raw.len() > ProviderReplay::MAX_BYTES {
        return Err(ChatCompletionsProtocolError::ReplayTooLarge);
    }
    check_json_depth(raw)?;
    let parsed: Value = serde_json::from_str(raw).map_err(|_| ChatCompletionsProtocolError::InvalidProviderState)?;
    let Value::Object(fields) = parsed else {
        return Err(ChatCompletionsProtocolError::InvalidProviderState);
    };
    let mut metadata_seen = false;
    for (key, value) in &fields {
        if REASONING_FIELDS.contains(&key.as_str()) {
            if !value.is_string() && !value.is_null() {
                return Err(ChatCompletionsProtocolError::InvalidProviderState);
            }
            metadata_seen = true;
        } else if key == "reasoning_details" {
            if !value.is_null() {
                let Value::Array(items) = value else {
                    return Err(ChatCompletionsProtocolError::InvalidProviderState);
                };
                if items.iter().any(|item| !item.is_object()) {
                    return Err(ChatCompletionsProtocolError::InvalidProviderState);
                }
            }
            metadata_seen = true;
        } else if key == ASSOCIATION_FIELD {
            let Value::Array(ids) = value else {
                return Err(ChatCompletionsProtocolError::InvalidProviderState);
            };
            if ids.len() > MAX_SELECTED_TOOLS {
                return Err(ChatCompletionsProtocolError::InvalidProviderState);
            }
            for (index, id) in ids.iter().enumerate() {
                let Value::String(text) = id else {
                    return Err(ChatCompletionsProtocolError::InvalidProviderState);
                };
                if text.is_empty() || text.len() > 256 {
                    return Err(ChatCompletionsProtocolError::InvalidProviderState);
                }
                for prior in &ids[..index] {
                    if prior == id {
                        return Err(ChatCompletionsProtocolError::InvalidProviderState);
                    }
                }
            }
        } else {
            return Err(ChatCompletionsProtocolError::InvalidProviderState);
        }
    }
    if !metadata_seen || !fields.contains_key(ASSOCIATION_FIELD) {
        return Err(ChatCompletionsProtocolError::InvalidProviderState);
    }
    Ok(fields)
}

fn replay_calls_match(fields: &Map<String, Value>, calls: &[trogonai_harness_types::ToolCall]) -> bool {
    let Some(Value::Array(ids)) = fields.get(ASSOCIATION_FIELD) else {
        return false;
    };
    if ids.len() != calls.len() {
        return false;
    }
    ids.iter()
        .zip(calls)
        .all(|(id, call)| matches!(id, Value::String(text) if text == call.wire_id().as_str()))
}

/// Joins every instruction into one system message.
///
/// The prompt lanes guarantee instructions are the only system messages and
/// that each is non-empty system text, so the join loses nothing and the
/// result is still the conversation's only system message.
fn combine_instructions(instructions: &[Message]) -> Vec<Message> {
    if instructions.len() < 2 {
        return instructions.to_vec();
    }
    let text = instructions
        .iter()
        .filter_map(Message::content)
        .collect::<Vec<_>>()
        .join("\n\n");
    vec![Message::system(text)]
}

fn write_messages(
    instructions: &[Message],
    messages: &[Message],
    projection: &ToolCallProjection,
    images: &trogonai_harness_contracts::provider::VerifiedImages,
    supports_vision: bool,
    tool_errors: ToolErrorPresentation,
) -> Result<Value, ChatCompletionsProtocolError> {
    let mut out = Vec::new();
    let mut pending_tool_images = Vec::new();
    for (combined_index, message) in instructions.iter().chain(messages).enumerate() {
        if let Message::Assistant {
            content: None,
            tool_calls,
            provider_replay,
            ..
        } = message
            && tool_calls.is_empty()
            && provider_replay.is_none()
        {
            continue;
        }
        if message.role() != Role::Tool && !pending_tool_images.is_empty() {
            out.push(tool_image_follow_up(std::mem::take(&mut pending_tool_images)));
        }
        let external = match message {
            Message::ExternalObservation { observation } => Some(
                observation
                    .render()
                    .map_err(|_| ChatCompletionsProtocolError::InvalidProviderPrompt)?,
            ),
            _ => None,
        };
        let tool_text = match message {
            Message::ToolResult { status, content, .. } => {
                Some(crate::tool_result::projected_text(*status, content, tool_errors))
            }
            _ => None,
        };
        let content = tool_text.as_deref().or_else(|| message.content());
        let mut item = to_value(&MessageItem {
            role: message.role().label(),
            content: external.as_deref().or(content),
        });
        if supports_vision && let Some(message_index) = combined_index.checked_sub(instructions.len()) {
            let snapshots = images.for_message(message_index);
            if !snapshots.is_empty() {
                let mut parts = Vec::with_capacity(snapshots.len() + 1);
                if let Some(content) = content
                    && !content.is_empty()
                {
                    parts.push(to_value(&TextPart {
                        kind: "text",
                        text: content,
                    }));
                }
                parts.extend(snapshots.iter().map(|snapshot| {
                    image_url_part(
                        snapshot.media_type(),
                        &trogonai_harness_text::base64::encode(snapshot.bytes()),
                    )
                }));
                item["content"] = Value::Array(parts);
            }
        }
        if message.role() == Role::Assistant {
            write_replay(&mut item, message)?;
            let tool_calls = message.tool_calls();
            if !tool_calls.is_empty() {
                item["tool_calls"] = Value::Array(
                    tool_calls
                        .iter()
                        .map(|call| {
                            Ok(to_value(&ToolCallItem {
                                id: projection.resolve(call.id.as_str()),
                                kind: "function",
                                function: CalledFunction {
                                    name: call.name.as_str(),
                                    arguments: replayed_arguments(call),
                                },
                            }))
                        })
                        .collect::<Result<_, ChatCompletionsProtocolError>>()?,
                );
            }
        }
        if message.role() == Role::Tool {
            let id = message
                .tool_call_id()
                .ok_or(ChatCompletionsProtocolError::InvalidToolCallId)?;
            item["tool_call_id"] = Value::from(projection.resolve(id.as_str()));
            if supports_vision
                && let Message::ToolResult {
                    status,
                    content,
                    memory,
                    ..
                } = message
                && !crate::tool_result::is_denied(*status, content)
                && let Some(memory) = memory
            {
                pending_tool_images.extend(memory.images().iter().cloned());
            }
        }
        out.push(item);
    }
    if !pending_tool_images.is_empty() {
        out.push(tool_image_follow_up(pending_tool_images));
    }
    Ok(Value::Array(out))
}

/// One message of the `messages` array before its images and replayed fields are added.
#[derive(Serialize)]
struct MessageItem<'a> {
    role: &'a str,
    content: Option<&'a str>,
}

#[derive(Serialize)]
struct ToolCallItem<'a> {
    id: &'a str,
    #[serde(rename = "type")]
    kind: &'static str,
    function: CalledFunction<'a>,
}

#[derive(Serialize)]
struct CalledFunction<'a> {
    name: &'a str,
    arguments: &'a str,
}

#[derive(Serialize)]
struct ImageUrlPart {
    #[serde(rename = "type")]
    kind: &'static str,
    image_url: ImageUrl,
}

#[derive(Serialize)]
struct ImageUrl {
    url: String,
}

fn image_url_part(media_type: &str, data: &str) -> Value {
    to_value(&ImageUrlPart {
        kind: "image_url",
        image_url: ImageUrl {
            url: format!("data:{media_type};base64,{data}"),
        },
    })
}

fn tool_image_follow_up(images: Vec<trogonai_harness_types::ToolImage>) -> Value {
    Value::Object(Map::from_iter([
        ("role".to_owned(), Value::String("user".to_owned())),
        (
            "content".to_owned(),
            Value::Array(
                images
                    .iter()
                    .map(|image| image_url_part(&image.mime_type, &image.data))
                    .collect(),
            ),
        ),
    ]))
}

fn write_replay(item: &mut Value, message: &Message) -> Result<(), ChatCompletionsProtocolError> {
    let Message::Assistant {
        provider_replay,
        tool_calls,
        ..
    } = message
    else {
        return Ok(());
    };
    let Some(replay) = provider_replay else {
        return Ok(());
    };
    let parsed = parse_replay(&replay.parts_json)?;
    if !replay_calls_match(&parsed, tool_calls) {
        return Err(ChatCompletionsProtocolError::InvalidProviderState);
    }
    let Some(object) = item.as_object_mut() else {
        return Err(ChatCompletionsProtocolError::InvalidProviderPrompt);
    };
    for (key, value) in parsed {
        if key == ASSOCIATION_FIELD {
            continue;
        }
        object.insert(key, value);
    }
    Ok(())
}

fn write_tool(function: &Function, policy: ToolDescriptions) -> Value {
    to_value(&ToolItem {
        kind: "function",
        function: DeclaredFunction {
            name: &function.name,
            description: &function.description(policy),
            parameters: &function.parameters(policy),
        },
    })
}

#[derive(Serialize)]
struct ToolItem<'a> {
    #[serde(rename = "type")]
    kind: &'static str,
    function: DeclaredFunction<'a>,
}

#[derive(Serialize)]
struct DeclaredFunction<'a> {
    name: &'a str,
    description: &'a str,
    parameters: &'a Value,
}

pub(crate) fn select_functions(
    tools: &ToolSelection,
    choice: &ToolChoice,
) -> Result<Vec<Function>, ChatCompletionsProtocolError> {
    let mut functions = Vec::new();
    if *choice == ToolChoice::None {
        return Ok(functions);
    }
    if tools.advertised.len() > MAX_SELECTED_TOOLS
        || tools.additional.len() > MAX_SELECTED_TOOLS
        || tools.selected_dynamic.len() > MAX_SELECTED_TOOLS
    {
        return Err(ChatCompletionsProtocolError::TooManyTools);
    }
    for tool in &tools.advertised {
        append_function(&mut functions, advertised_function(tool))?;
    }
    for tool in &tools.additional {
        if functions.iter().any(|function| function.name == tool.name.as_str()) {
            continue;
        }
        append_function(&mut functions, advertised_function(tool))?;
    }
    for tool in &tools.selected_dynamic {
        if functions.iter().any(|function| function.name == tool.name.as_str()) {
            continue;
        }
        if tool.input_schema.get("type").and_then(Value::as_str) != Some("object") {
            return Err(ChatCompletionsProtocolError::InvalidToolSchema);
        }
        validate_dynamic_schema(&tool.input_schema, 0, &mut SchemaBudget::new())?;
        append_function(
            &mut functions,
            Function {
                name: tool.name.as_str().to_owned(),
                description: tool.description.clone(),
                schema: FunctionSchema::Dynamic(tool.input_schema.clone()),
            },
        )?;
    }
    if *choice == ToolChoice::Required && functions.is_empty() {
        return Err(ChatCompletionsProtocolError::RequiredToolMissing);
    }
    Ok(functions)
}

fn advertised_function(tool: &ToolSpec) -> Function {
    Function {
        name: tool.name.as_str().to_owned(),
        description: tool.description.clone(),
        schema: FunctionSchema::Builtin(tool.input_schema.clone()),
    }
}

fn append_function(functions: &mut Vec<Function>, function: Function) -> Result<(), ChatCompletionsProtocolError> {
    validate_name(&function.name)?;
    if functions.len() == MAX_SELECTED_TOOLS {
        return Err(ChatCompletionsProtocolError::TooManyTools);
    }
    if functions.iter().any(|prior| prior.name == function.name) {
        return Err(ChatCompletionsProtocolError::InvalidToolSelection);
    }
    functions.push(function);
    Ok(())
}

fn validate_dynamic_schema(
    value: &Value,
    depth: usize,
    budget: &mut SchemaBudget,
) -> Result<(), ChatCompletionsProtocolError> {
    if depth > MAX_JSON_DEPTH {
        return Err(ChatCompletionsProtocolError::JsonTooDeep);
    }
    if budget.nodes == 0 {
        return Err(ChatCompletionsProtocolError::InvalidToolSchema);
    }
    budget.nodes -= 1;
    match value {
        Value::Object(fields) => {
            for (key, item) in fields {
                budget.consume_string(key)?;
                validate_dynamic_schema(item, depth + 1, budget)?;
            }
        }
        Value::Array(items) => {
            for item in items {
                validate_dynamic_schema(item, depth + 1, budget)?;
            }
        }
        Value::String(text) => {
            budget.consume_string(text)?;
        }
        Value::Number(number) => {
            if let Some(value) = number.as_f64()
                && !value.is_finite()
            {
                return Err(ChatCompletionsProtocolError::InvalidToolSchema);
            }
        }
        Value::Bool(_) | Value::Null => {}
    }
    Ok(())
}

fn validate_name(name: &str) -> Result<(), ChatCompletionsProtocolError> {
    if name.is_empty() || name.len() > MAX_NAME_BYTES {
        return Err(ChatCompletionsProtocolError::InvalidToolName);
    }
    for byte in name.bytes() {
        if !byte.is_ascii_alphanumeric() && byte != b'_' && byte != b'-' && byte != b'.' {
            return Err(ChatCompletionsProtocolError::InvalidToolName);
        }
    }
    Ok(())
}

fn validate_arguments(text: &str) -> Result<(), ChatCompletionsProtocolError> {
    check_json_depth(text)?;
    if ArgumentIntegrity::classify_function_input(text) != ArgumentIntegrity::Valid {
        return Err(ChatCompletionsProtocolError::InvalidToolArguments);
    }
    Ok(())
}

pub(crate) fn check_json_depth(text: &str) -> Result<(), ChatCompletionsProtocolError> {
    let mut depth = 0usize;
    let mut quoted = false;
    let mut escaped = false;
    for byte in text.bytes() {
        if quoted {
            if escaped {
                escaped = false;
            } else if byte == b'\\' {
                escaped = true;
            } else if byte == b'"' {
                quoted = false;
            }
        } else {
            match byte {
                b'"' => quoted = true,
                b'{' | b'[' => {
                    if depth == MAX_JSON_DEPTH {
                        return Err(ChatCompletionsProtocolError::JsonTooDeep);
                    }
                    depth += 1;
                }
                b'}' | b']' => {
                    depth = depth.saturating_sub(1);
                }
                _ => {}
            }
        }
    }
    Ok(())
}

fn tool_choice_label(choice: &ToolChoice) -> &str {
    match choice {
        ToolChoice::Auto => "auto",
        ToolChoice::None => "none",
        ToolChoice::Required | ToolChoice::Named(_) => "required",
    }
}

fn map_tool_call_id_error(_error: ToolCallIdError) -> ChatCompletionsProtocolError {
    ChatCompletionsProtocolError::InvalidToolCallId
}

#[cfg(test)]
mod tests;
