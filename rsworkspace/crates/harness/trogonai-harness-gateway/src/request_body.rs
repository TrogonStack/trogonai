//! Writing the body of one turn's request.

use serde::Serialize;
use serde_json::{Map, Value};
use trogonai_harness_contracts::provider::{
    DynamicFunctionTool, ProviderOptions, ProviderRequest, StructuredResponseFormat, ToolChoice,
};
use trogonai_harness_contracts::reasoning_wire_value;
use trogonai_harness_contracts::schema::{capped_description, capped_schema_descriptions};
use trogonai_harness_contracts::tool::ToolSpec;
use trogonai_harness_images::VerifiedSnapshot;
use trogonai_harness_text::base64;
use trogonai_harness_types::chat::{Message, ProviderReplay, ToolCall};
use trogonai_harness_types::memory::ToolResultMemory;
use trogonai_harness_types::provider::ProviderId;
use trogonai_harness_types::{ToolImage, ToolOutputFragment, ToolStatus};

use crate::wire::{TextPart, to_value};

mod constants;
use constants::TOOL_IMAGE_FOLLOWUP_TEXT;

/// A request that cannot be written as JSON.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum MalformedRequestError {
    /// A hard routing restriction excludes the premium provider.
    #[error("Ultrafast requires routing that permits openai")]
    PremiumRouting,
    /// A tool call in the conversation carries arguments that are not one
    /// complete JSON document.
    ///
    /// Refusing names the call instead.
    ///
    /// [`ArgumentIntegrity`]: trogonai_harness_types::ArgumentIntegrity
    #[error("tool call `{id}` to `{name}` carries arguments that are not JSON")]
    ToolCallArguments {
        /// The call.
        id: String,
        /// The tool it named.
        name: String,
    },
    /// A structured response format whose schema is not a JSON object.
    #[error("the structured response format `{0}` has a schema that is not an object")]
    ResponseSchema(String),
    /// A message carries attachments whose bytes nobody resolved.
    ///
    /// Nothing here has a filesystem under it, so the bytes arrive as [`VerifiedImages`] from
    /// whoever owns the turn, and a message whose attachments are missing from it is refused
    /// rather than sent without the images the person attached.
    #[error("message {message_index} carries {count} image(s) whose bytes were not resolved")]
    UnresolvedImages {
        /// Position of the message in the conversation.
        message_index: usize,
        /// How many attachments it carries.
        count: usize,
    },
    /// Image bytes were offered for something that is not a user prompt.
    ///
    /// Only a prompt can carry images.
    #[error("message {message_index} is not a user prompt and cannot carry images")]
    ImagesOffTheirMessage {
        /// Position the bytes were offered for.
        message_index: usize,
    },
    /// Provider replay on an assistant message does not match what the encoder
    /// can write for this route.
    #[error("provider replay is not valid for this turn")]
    InvalidProviderReplay,
}

/// The name this type had before it carried the `Error` suffix.
pub type MalformedRequest = MalformedRequestError;

/// A body that headers cannot be added to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("a request body that is not a JSON object cannot carry headers")]
pub struct NotAnObjectBodyError;
/// Former name of [`NotAnObjectBodyError`].
pub type NotAnObjectBody = NotAnObjectBodyError;

/// The JSON body for one turn.
///
/// # Errors
///
/// Returns [`MalformedRequestError`] when some part of the conversation cannot be
/// written as JSON at all, rather than sending a body the gateway will reject
/// without saying which part was at fault.
pub fn request_body(request: &ProviderRequest) -> Result<String, MalformedRequestError> {
    advertised_request_body(request, &request.tools, &request.selected_dynamic, &request.tool_choice)
}

/// The same body, advertising something other than what the request carries.
///
/// A turn that must be answered by looking at an image advertises the vision
/// tool and nothing else, and one that may look advertises it alongside
/// everything else. Which tools are offered is the only thing that changes, so
/// it is an argument here rather than a second copy of the encoder.
///
/// `selected_dynamic` is separate from `tools` because a vision-required turn
/// offers the vision tool alone and passes none, matching `buildAgentToolsJson`.
/// A dynamic tool whose name is already advertised is skipped rather than sent
/// twice, the way `toolNameSelected` decides it.
///
/// # Errors
///
/// Returns [`MalformedRequestError`], as [`request_body`] does.
pub(crate) fn advertised_request_body(
    request: &ProviderRequest,
    tools: &[ToolSpec],
    selected_dynamic: &[DynamicFunctionTool],
    tool_choice: &ToolChoice,
) -> Result<String, MalformedRequestError> {
    let mut declared: Vec<Value> = tools.iter().map(tool_declaration).collect();
    declared.extend(
        selected_dynamic
            .iter()
            .filter(|tool| !tool_name_selected(tools, tool.name.as_str()))
            .map(dynamic_function_declaration),
    );
    declared_request_body(request, declared, tool_choice)
}

/// The body of a turn whose tools the provider runs on the runtime's behalf.
///
/// A provider tool is not a [`ToolSpec`]: the runtime never dispatches it, has no schema for its
/// arguments and no name of its own for it, so what goes on the wire is the provider's own
/// description of it. The rest of the turn is written the way every other turn is, which is why
/// this is an argument rather than a second encoder.
///
/// # Errors
///
/// Returns [`MalformedRequestError`], as [`request_body`] does.
pub fn provider_tool_request_body(
    request: &ProviderRequest,
    provider_tools: Vec<Value>,
) -> Result<String, MalformedRequestError> {
    declared_request_body(request, provider_tools, &request.tool_choice)
}

/// The body of one turn, with its tools already written.
fn declared_request_body(
    request: &ProviderRequest,
    tools: Vec<Value>,
    tool_choice: &ToolChoice,
) -> Result<String, MalformedRequestError> {
    let images = &request.images;
    for message_index in images.message_indexes() {
        if !matches!(request.messages.get(message_index), Some(Message::User { .. })) {
            return Err(MalformedRequestError::ImagesOffTheirMessage { message_index });
        }
    }

    let mut body = Map::new();

    let options = &request.options.provider;
    if options.service_tier.enabled()
        && options.routing.strict()
        && !options.routing.order().slugs().is_empty()
        && !options
            .routing
            .order()
            .slugs()
            .iter()
            .any(|slug| slug.as_str() == "openai")
    {
        return Err(MalformedRequestError::PremiumRouting);
    }

    let mut prompt = Vec::with_capacity(request.messages.len());
    let mut index = 0;
    while index < request.messages.len() {
        if matches!(request.messages[index], Message::ToolResult { .. }) {
            let group_len = tool_result_group_len(&request.messages[index..]);
            let group = &request.messages[index..index + group_len];
            prompt.push(tool_result_group(group)?);
            prompt.extend(tool_image_followup(group));
            index += group_len;
            continue;
        }
        prompt.push(prompt_entry(
            &request.messages[index],
            index,
            images.for_message(index),
        )?);
        index += 1;
    }
    body.insert("prompt".to_owned(), Value::Array(prompt));
    body.insert("tools".to_owned(), Value::Array(tools));
    body.insert("toolChoice".to_owned(), tool_choice_json(tool_choice));

    if let Some(format) = &request.options.response_format {
        body.insert("responseFormat".to_owned(), response_format(format)?);
    }
    if let Some(limit) = request.options.max_output_tokens {
        body.insert("maxOutputTokens".to_owned(), Value::from(limit));
    }
    if let Some(effort) = &options.reasoning {
        body.insert("reasoning".to_owned(), Value::from(reasoning_wire_value(effort)));
    }
    if let Some(negotiated) = provider_options(options) {
        body.insert("providerOptions".to_owned(), negotiated);
    }

    Ok(Value::Object(body).to_string())
}

/// The same body, saying which program is asking.
///
/// The gateway reads the user agent out of the body rather than off the
/// request, and the caller that knows it is the transport rather than the
/// encoder, so it is added afterwards to a body that is already written.
///
/// # Errors
///
/// Returns [`NotAnObjectBodyError`] when the body is not something a member can be
/// added to, which is what an empty body or a truncated one looks like from
/// here.
pub fn with_request_user_agent(body: &str, user_agent: &str) -> Result<String, NotAnObjectBodyError> {
    if !body.ends_with('}') {
        return Err(NotAnObjectBodyError);
    }
    let name = Value::String(user_agent.to_owned());
    let mut extended = String::with_capacity(body.len() + user_agent.len() + 32);
    extended.push_str(&body[..body.len() - 1]);
    extended.push_str(",\"headers\":{\"user-agent\":");
    extended.push_str(&name.to_string());
    extended.push_str("}}");
    Ok(extended)
}

/// The provider-specific knobs, when any of them were turned.
///
/// Two providers read this object and they do not share a key, so a request
/// that asks for neither omits the object rather than sending an empty one.
///
/// Caching is asked for here, once for the request, rather than marked on the
/// messages that may be served from the cache. Where the cache is worth
/// keeping is something the gateway can see about a prompt it is holding and
/// The runtime cannot.
fn provider_options(options: &ProviderOptions) -> Option<Value> {
    let routing = &options.routing;
    let premium = options.service_tier.enabled();
    let gateway = premium || options.fast || options.prompt_caching || !routing.is_gateway_default();
    if !gateway && options.parallel_tool_calls.is_none() {
        return None;
    }
    let asked = gateway.then(|| {
        let order = || -> Vec<&str> {
            routing
                .order()
                .slugs()
                .iter()
                .map(trogonai_harness_types::ProviderSlug::as_str)
                .collect()
        };
        let routed = !premium && !routing.is_gateway_default();
        GatewayOptions {
            speed: (options.fast && !premium).then_some("fast"),
            caching: options.prompt_caching.then_some("auto"),
            only: if premium {
                Some(vec!["openai"])
            } else {
                (routed && routing.strict()).then(order)
            },
            order: (routed && !routing.strict()).then(order),
        }
    });
    Some(to_value(&ProviderOptionsWire {
        gateway: asked,
        openai: premium.then_some(ServiceTier {
            service_tier: "ultrafast",
        }),
        xai: options
            .parallel_tool_calls
            .map(|parallel_tool_calls| ParallelToolCalls { parallel_tool_calls }),
    }))
}

/// What the gateway is asked for on the request's behalf.
///
/// `only` and `order` are never both present: a premium request pins `openai`, a strict routing
/// names the only providers, and a loose one names the order to try.
#[derive(Serialize)]
struct GatewayOptions<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    speed: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    caching: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    only: Option<Vec<&'a str>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    order: Option<Vec<&'a str>>,
}

#[derive(Serialize)]
struct ServiceTier {
    #[serde(rename = "serviceTier")]
    service_tier: &'static str,
}

#[derive(Serialize)]
struct ParallelToolCalls {
    #[serde(rename = "parallelToolCalls")]
    parallel_tool_calls: bool,
}

#[derive(Serialize)]
struct ProviderOptionsWire<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    gateway: Option<GatewayOptions<'a>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    openai: Option<ServiceTier>,
    #[serde(skip_serializing_if = "Option::is_none")]
    xai: Option<ParallelToolCalls>,
}

#[derive(Serialize)]
struct ToolChoiceWire<'a> {
    #[serde(rename = "type")]
    kind: &'a str,
    #[serde(rename = "toolName", skip_serializing_if = "Option::is_none")]
    tool_name: Option<&'a str>,
}

fn tool_choice_json(choice: &ToolChoice) -> Value {
    to_value(&match choice {
        ToolChoice::Named(name) => ToolChoiceWire {
            kind: "tool",
            tool_name: Some(name.as_str()),
        },
        other => ToolChoiceWire {
            kind: other.label(),
            tool_name: None,
        },
    })
}

/// One function the gateway may call, as the tools array lists it.
#[derive(Serialize)]
struct FunctionDeclaration<'a> {
    #[serde(rename = "type")]
    kind: &'static str,
    name: &'a str,
    description: &'a str,
    #[serde(rename = "inputSchema")]
    input_schema: &'a Value,
}

impl<'a> FunctionDeclaration<'a> {
    const fn new(name: &'a str, description: &'a str, input_schema: &'a Value) -> Self {
        Self {
            kind: "function",
            name,
            description,
            input_schema,
        }
    }
}

pub(crate) fn tool_declaration(spec: &ToolSpec) -> Value {
    to_value(&FunctionDeclaration::new(
        spec.name.as_str(),
        capped_description(&spec.description).as_ref(),
        capped_schema_descriptions(&spec.input_schema).as_ref(),
    ))
}

/// One MCP tool whose schema arrived as JSON rather than through the registry.
///
/// The wire shape matches [`tool_declaration`] because the gateway reads both the same way.
pub(crate) fn dynamic_function_declaration(tool: &trogonai_harness_contracts::provider::DynamicFunctionTool) -> Value {
    to_value(&FunctionDeclaration::new(
        tool.name.as_str(),
        capped_description(&tool.description).as_ref(),
        capped_schema_descriptions(&tool.input_schema).as_ref(),
    ))
}

/// Whether `expected` is already among the advertised tool names.
///
/// A dynamic or bundled schema whose name the turn already advertises is skipped rather than
/// sent twice.
#[must_use]
pub(crate) fn tool_name_selected(advertised: &[ToolSpec], expected: &str) -> bool {
    advertised.iter().any(|tool| tool.name.as_str() == expected)
}

/// The tool schemas one turn advertises, serialized once up front.
///
/// [`advertised_request_body`] writes the same declarations inline because it
/// is already building one wire body; a turn's system preamble wants this
/// array ahead of any particular request being built at all, so this exposes
/// that same encoding on its own rather than making every caller re-derive it.
#[must_use]
pub fn tool_declarations_json(tools: &[ToolSpec]) -> String {
    Value::Array(tools.iter().map(tool_declaration).collect()).to_string()
}

fn response_format(format: &StructuredResponseFormat) -> Result<Value, MalformedRequestError> {
    if !format.schema.is_object() {
        return Err(MalformedRequestError::ResponseSchema(format.name.clone()));
    }
    Ok(to_value(&ResponseFormatWire {
        kind: "json",
        name: &format.name,
        description: &format.description,
        schema: &format.schema,
    }))
}

#[derive(Serialize)]
struct ResponseFormatWire<'a> {
    #[serde(rename = "type")]
    kind: &'static str,
    name: &'a str,
    description: &'a str,
    schema: &'a Value,
}

/// One message of the `prompt` array: a role and the parts it said.
#[derive(Serialize)]
struct PromptEntry<C: Serialize> {
    role: &'static str,
    content: C,
}

/// One entry of the `prompt` array.
///
/// The four roles the gateway knows are not the five variants the runtime keeps.
fn prompt_entry(
    message: &Message,
    message_index: usize,
    snapshots: &[VerifiedSnapshot],
) -> Result<Value, MalformedRequestError> {
    let entry = match message {
        Message::System { content, .. } => to_value(&PromptEntry {
            role: "system",
            content,
        }),
        Message::User { content, images, .. } => {
            if snapshots.is_empty() && !images.is_empty() {
                return Err(MalformedRequestError::UnresolvedImages {
                    message_index,
                    count: images.len(),
                });
            }
            let mut parts = text_parts(content);
            parts.extend(snapshots.iter().map(image_part));
            to_value(&PromptEntry {
                role: "user",
                content: parts,
            })
        }
        Message::ExternalObservation { observation } => to_value(&PromptEntry {
            role: "user",
            content: text_parts(
                &observation
                    .render()
                    .map_err(|_| MalformedRequestError::InvalidProviderReplay)?,
            ),
        }),
        Message::PermissionFeedback { content, .. } => to_value(&PromptEntry {
            role: "user",
            content: text_parts(content),
        }),
        Message::Assistant {
            content,
            tool_calls,
            provider_replay,
            ..
        } => {
            if let Some(replay) = provider_replay {
                return replay_prompt_entry(content.as_deref().unwrap_or_default(), replay, tool_calls);
            }
            let mut parts = text_parts(content.as_deref().unwrap_or_default());
            for call in tool_calls {
                parts.push(tool_call_part(call, None)?);
            }
            to_value(&PromptEntry {
                role: "assistant",
                content: parts,
            })
        }
        Message::ToolResult { .. } | Message::ContextNote { .. } | Message::ContextSnapshot { .. } => {
            return Err(MalformedRequestError::InvalidProviderReplay);
        }
    };
    Ok(entry)
}

fn tool_result_group_len(messages: &[Message]) -> usize {
    messages
        .iter()
        .take_while(|message| matches!(message, Message::ToolResult { .. }))
        .count()
}

fn tool_result_group(results: &[Message]) -> Result<Value, MalformedRequestError> {
    let mut parts = Vec::with_capacity(results.len());
    for result in results {
        let Message::ToolResult {
            tool_call_id,
            tool_name,
            content,
            status,
            memory,
            ..
        } = result
        else {
            return Err(MalformedRequestError::InvalidProviderReplay);
        };
        parts.push(tool_result_part(
            tool_call_id,
            tool_name,
            content,
            *status,
            memory.as_ref().map(ToolResultMemory::images).unwrap_or(&[]),
            memory.as_ref().map(ToolResultMemory::output_fragments).unwrap_or(&[]),
        )?);
    }
    Ok(to_value(&PromptEntry {
        role: "tool",
        content: parts,
    }))
}

/// Images a tool result may show the model.
///
/// A permission-denied call never ran, so whatever images it holds never leave
/// the process.
fn deliverable_images(result: &Message) -> &[ToolImage] {
    let Message::ToolResult {
        content,
        status,
        memory: Some(memory),
        ..
    } = result
    else {
        return &[];
    };
    if crate::tool_result::is_denied(*status, content) {
        return &[];
    }
    memory.images()
}

/// The user message carrying a tool run's images, written after every
/// acknowledgement in the run.
///
/// A user-position file part is the one image position every gateway route
/// renders as vision input; images inside a tool result are ignored by several
/// routes, and the gateway spec no longer has the `image-data` part.
fn tool_image_followup(results: &[Message]) -> Option<Value> {
    let files: Vec<Value> = results
        .iter()
        .flat_map(deliverable_images)
        .map(|image| to_value(&FilePart::new(&image.mime_type, &image.data)))
        .collect();
    if files.is_empty() {
        return None;
    }
    let mut content = Vec::with_capacity(files.len() + 1);
    content.push(to_value(&TextPart {
        kind: "text",
        text: TOOL_IMAGE_FOLLOWUP_TEXT,
    }));
    content.extend(files);
    Some(to_value(&PromptEntry { role: "user", content }))
}

fn tool_result_part(
    tool_call_id: &trogonai_harness_types::ToolCallId,
    tool_name: &trogonai_harness_types::ToolName,
    content: &str,
    status: ToolStatus,
    tool_images: &[ToolImage],
    output_fragments: &[ToolOutputFragment],
) -> Result<Value, MalformedRequestError> {
    let failed = status == ToolStatus::Error;
    let denied = crate::tool_result::is_denied(status, content);
    let part = |output: Value| {
        to_value(&ToolResultPart {
            kind: "tool-result",
            tool_call_id: tool_call_id.as_str(),
            tool_name: tool_name.as_str(),
            output,
        })
    };
    if !failed
        && !denied
        && tool_images.is_empty()
        && let [ToolOutputFragment::Json(structured)] = output_fragments
    {
        return Ok(part(to_value(&JsonOutput {
            kind: "json",
            value: structured.value(),
        })));
    }
    if !tool_images.is_empty() && !denied {
        let text = if failed {
            format!("Tool error: {content}")
        } else {
            content.to_owned()
        };
        return Ok(part(to_value(&ContentOutput {
            kind: "content",
            value: [TextPart {
                kind: "text",
                text: &text,
            }],
        })));
    }
    let output_type = if denied {
        "execution-denied"
    } else if failed {
        "error-text"
    } else {
        "text"
    };
    Ok(part(to_value(&TextOutput {
        kind: output_type,
        reason: denied.then_some(content),
        value: (!denied).then_some(content),
    })))
}

/// One tool run's acknowledgement.
#[derive(Serialize)]
struct ToolResultPart<'a> {
    #[serde(rename = "type")]
    kind: &'static str,
    #[serde(rename = "toolCallId")]
    tool_call_id: &'a str,
    #[serde(rename = "toolName")]
    tool_name: &'a str,
    output: Value,
}

#[derive(Serialize)]
struct JsonOutput<'a> {
    #[serde(rename = "type")]
    kind: &'static str,
    value: &'a Value,
}

#[derive(Serialize)]
struct ContentOutput<'a> {
    #[serde(rename = "type")]
    kind: &'static str,
    value: [TextPart<'a>; 1],
}

/// The text a tool answered with, under the key its outcome calls for: `reason` for a denial and
/// `value` otherwise.
#[derive(Serialize)]
struct TextOutput<'a> {
    #[serde(rename = "type")]
    kind: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    value: Option<&'a str>,
}

/// A file part: the media type beside the bytes the model reads.
#[derive(Serialize)]
struct FilePart<'a> {
    #[serde(rename = "type")]
    kind: &'static str,
    #[serde(rename = "mediaType")]
    media_type: &'a str,
    data: FileData<'a>,
}

impl<'a> FilePart<'a> {
    const fn new(media_type: &'a str, data: &'a str) -> Self {
        Self {
            kind: "file",
            media_type,
            data: FileData { kind: "data", data },
        }
    }
}

#[derive(Serialize)]
struct FileData<'a> {
    #[serde(rename = "type")]
    kind: &'static str,
    data: &'a str,
}

fn replay_prompt_entry(
    content: &str,
    replay: &ProviderReplay,
    tool_calls: &[ToolCall],
) -> Result<Value, MalformedRequestError> {
    if replay.source.provider != ProviderId::Gateway {
        return Err(MalformedRequestError::InvalidProviderReplay);
    }
    if replay.parts_json.len() > ProviderReplay::MAX_BYTES {
        return Err(MalformedRequestError::InvalidProviderReplay);
    }
    let parsed: Value =
        serde_json::from_str(&replay.parts_json).map_err(|_| MalformedRequestError::InvalidProviderReplay)?;
    let Value::Array(parts) = parsed else {
        return Err(MalformedRequestError::InvalidProviderReplay);
    };
    let mut seen = vec![false; tool_calls.len()];
    let mut out = Vec::new();
    let mut text_end = 0;
    for part in parts {
        let Value::Object(object) = part else {
            return Err(MalformedRequestError::InvalidProviderReplay);
        };
        let Some(Value::String(kind)) = object.get("type") else {
            return Err(MalformedRequestError::InvalidProviderReplay);
        };
        let metadata = object.get("providerOptions");
        match kind.as_str() {
            "reasoning" => {
                let Some(Value::String(text)) = object.get("text") else {
                    return Err(MalformedRequestError::InvalidProviderReplay);
                };
                out.push(replay_reasoning_part(text, metadata)?);
            }
            "text" => {
                let Some(Value::Number(offset)) = object.get("offset") else {
                    return Err(MalformedRequestError::InvalidProviderReplay);
                };
                let Some(Value::Number(length)) = object.get("length") else {
                    return Err(MalformedRequestError::InvalidProviderReplay);
                };
                let offset = offset
                    .as_u64()
                    .and_then(|value| usize::try_from(value).ok())
                    .ok_or(MalformedRequestError::InvalidProviderReplay)?;
                let length = length
                    .as_u64()
                    .and_then(|value| usize::try_from(value).ok())
                    .ok_or(MalformedRequestError::InvalidProviderReplay)?;
                if offset > content.len() || length > content.len() - offset {
                    return Err(MalformedRequestError::InvalidProviderReplay);
                }
                if offset != text_end && !separates_replayed_text(content, text_end, offset) {
                    return Err(MalformedRequestError::InvalidProviderReplay);
                }
                text_end = offset + length;
                let text = content
                    .get(offset..text_end)
                    .ok_or(MalformedRequestError::InvalidProviderReplay)?;
                out.push(replay_text_part(text, metadata)?);
            }
            "tool-call" => {
                let Some(Value::String(id)) = object.get("toolCallId") else {
                    return Err(MalformedRequestError::InvalidProviderReplay);
                };
                let index = tool_calls
                    .iter()
                    .position(|call| call.id.as_str() == id)
                    .ok_or(MalformedRequestError::InvalidProviderReplay)?;
                if seen[index] {
                    return Err(MalformedRequestError::InvalidProviderReplay);
                }
                seen[index] = true;
                out.push(tool_call_part(&tool_calls[index], metadata)?);
            }
            _ => return Err(MalformedRequestError::InvalidProviderReplay),
        }
    }
    if text_end < content.len() {
        out.push(to_value(&TextPart {
            kind: "text",
            text: &content[text_end..],
        }));
    }
    for (call, seen) in tool_calls.iter().zip(seen) {
        if !seen {
            out.push(tool_call_part(call, None)?);
        }
    }
    Ok(to_value(&PromptEntry {
        role: "assistant",
        content: out,
    }))
}

/// Whether a gap between two replayed spans is the separator that set apart
/// two provider messages after the first one said something.
fn separates_replayed_text(content: &str, text_end: usize, offset: usize) -> bool {
    text_end > 0 && content.get(text_end..offset) == Some(ProviderReplay::MESSAGE_SEPARATOR)
}

fn replay_reasoning_part(text: &str, metadata: Option<&Value>) -> Result<Value, MalformedRequestError> {
    let mut part = to_value(&TextPart {
        kind: "reasoning",
        text,
    });
    append_replay_metadata(&mut part, metadata)?;
    Ok(part)
}

fn replay_text_part(text: &str, metadata: Option<&Value>) -> Result<Value, MalformedRequestError> {
    let mut part = to_value(&TextPart { kind: "text", text });
    append_replay_metadata(&mut part, metadata)?;
    Ok(part)
}

fn append_replay_metadata(part: &mut Value, metadata: Option<&Value>) -> Result<(), MalformedRequestError> {
    let Some(metadata) = metadata else {
        return Ok(());
    };
    let Value::Object(metadata) = metadata else {
        return Err(MalformedRequestError::InvalidProviderReplay);
    };
    for value in metadata.values() {
        if !value.is_object() {
            return Err(MalformedRequestError::InvalidProviderReplay);
        }
    }
    if let Value::Object(object) = part {
        object.insert("providerOptions".to_owned(), Value::Object(metadata.clone()));
    }
    Ok(())
}

/// The text part of a message, or no parts at all when there is no text.
///
/// An empty string is not a part.
fn text_parts(content: &str) -> Vec<Value> {
    if content.is_empty() {
        return Vec::new();
    }
    vec![to_value(&TextPart {
        kind: "text",
        text: content,
    })]
}

/// One image, inlined as the bytes themselves.
///
/// The gateway takes a file part with the media type beside the data, which is
/// why a snapshot whose format was never checked against its bytes cannot be
/// written here: [`VerifiedSnapshot`] is the only way to hold one.
fn image_part(snapshot: &VerifiedSnapshot) -> Value {
    to_value(&FilePart::new(snapshot.media_type(), &base64::encode(snapshot.bytes())))
}

#[derive(Serialize)]
struct ToolCallPart<'a> {
    #[serde(rename = "type")]
    kind: &'static str,
    #[serde(rename = "toolCallId")]
    tool_call_id: &'a str,
    #[serde(rename = "toolName")]
    tool_name: &'a str,
    input: &'a Value,
}

fn tool_call_part(call: &ToolCall, metadata: Option<&Value>) -> Result<Value, MalformedRequestError> {
    let input: Value =
        serde_json::from_str(&call.arguments_json).map_err(|_| MalformedRequestError::ToolCallArguments {
            id: call.id.as_str().to_owned(),
            name: call.name.as_str().to_owned(),
        })?;
    let mut part = to_value(&ToolCallPart {
        kind: "tool-call",
        tool_call_id: call.id.as_str(),
        tool_name: call.name.as_str(),
        input: &input,
    });
    append_replay_metadata(&mut part, metadata)?;
    Ok(part)
}

#[cfg(test)]
mod tests;
