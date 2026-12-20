//! Anthropic Messages request encoding and replay projection.

use serde::Serialize;
use serde_json::{Map, Value};
use trogonai_harness_contracts::provider::{RequestData, ToolChoice, VerifiedImages};
use trogonai_harness_contracts::schema::capped_description;
use trogonai_harness_types::chat::{Message, ProviderReplay, Role, ToolCall};
use trogonai_harness_types::provider::ProviderSelection;
use trogonai_harness_types::{ToolStatus, project_provider_replay};

use crate::anthropic_messages_reducer::AnthropicReducerError;
use crate::chat_completions_protocol::{
    ASSOCIATION_FIELD, ChatCompletionsProtocolError, Function, FunctionSchema, MAX_SELECTED_TOOLS, check_json_depth,
    replayed_arguments, select_functions, validate_history, validate_request,
};
use crate::tool_call_ids::ToolCallProjection;
use crate::wire::{TextPart, ToolUseReference, to_value};

mod constants;
pub use crate::anthropic_replay::REPLAY_FIELD;
pub(crate) use crate::anthropic_replay::write_replay;
pub use constants::{DEFAULT_MAX_TOKENS, SERVER_SIDE_FALLBACK_BETA, THINKING_BINDING_BETA};
use constants::{DEFERRED_TOOLS, EMPTY_ERROR_RESULT, MAX_NAME_BYTES, TOOL_SEARCH_NAME, TOOL_SEARCH_TYPE};

/// The `anthropic-version` header value a provider sends.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AnthropicVersion(String);

impl AnthropicVersion {
    /// The version sent unless a provider overrides it.
    pub const DEFAULT: &'static str = "2026-10-21";

    /// Accepts a `YYYY-MM-DD` version.
    ///
    /// # Errors
    ///
    /// Returns [`InvalidAnthropicVersionError`] for any other shape, so a typo
    /// cannot reach a header.
    pub fn new(raw: &str) -> Result<Self, InvalidAnthropicVersionError> {
        let bytes = raw.as_bytes();
        let shaped = bytes.len() == 10
            && bytes.iter().enumerate().all(|(index, byte)| {
                if matches!(index, 4 | 7) {
                    *byte == b'-'
                } else {
                    byte.is_ascii_digit()
                }
            });
        if shaped {
            Ok(Self(raw.to_owned()))
        } else {
            Err(InvalidAnthropicVersionError)
        }
    }

    /// The header value.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl Default for AnthropicVersion {
    fn default() -> Self {
        Self(Self::DEFAULT.to_owned())
    }
}

/// An `anthropic-version` value that is not a `YYYY-MM-DD` date.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("invalid anthropic version")]
pub struct InvalidAnthropicVersionError;
/// Former name of [`InvalidAnthropicVersionError`].
pub type InvalidAnthropicVersion = InvalidAnthropicVersionError;

/// What a request asks the API to do with thinking it can no longer verify.
///
/// A thinking block is signed against everything before it. This runtime
/// edits history (compaction, dropped calls, changing tool sets), and each
/// edit invalidates later blocks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ThinkingBinding {
    /// Ask the API to drop blocks that fail the check and carry on.
    #[default]
    DropMismatched,
    /// Send no binding control, for endpoints that refuse the beta.
    Unmanaged,
}

/// How long a cache entry the request writes stays alive without a read.
///
/// A read refreshes the entry on either lifetime. The hour costs twice the
/// input price per written token where five minutes costs a quarter more, so
/// it pays off only when requests sharing a prefix are often more than five
/// minutes apart.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CacheTtl {
    /// The API default.
    #[default]
    FiveMinutes,
    /// The extended lifetime.
    OneHour,
}

/// How a model is asked to think.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ThinkingMode {
    /// Adaptive thinking, with readable summaries.
    #[default]
    Adaptive,
    /// No thinking field at all, for models that predate adaptive thinking.
    Omitted,
}

/// Whether a request a safety classifier declines is answered by another model.
///
/// Off unless a model's definition turns it on: a person paying for one model
/// has not agreed to be answered by a different one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RefusalFallback {
    /// The declined turn ends as a refusal.
    #[default]
    Off,
    /// The API retries the request on the model it picks for the refusal's
    /// category.
    ServerDefault,
}

/// Per-provider options of the Anthropic Messages protocol.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct AnthropicMessagesOptions {
    /// The API version header.
    pub version: AnthropicVersion,
    /// What to ask about thinking the API can no longer verify.
    pub thinking_binding: ThinkingBinding,
    /// How long the cache entries a request writes live.
    pub cache_ttl: CacheTtl,
}

/// Options applied while one Messages body is built.
#[derive(Debug, Clone)]
pub struct Options {
    /// The configured authority binding replay must match.
    pub provider: ProviderSelection,
    /// Whether the model accepts image blocks.
    pub supports_vision: bool,
    /// How the model is asked to think.
    pub thinking: ThinkingMode,
    /// What to ask about thinking the API can no longer verify.
    pub thinking_binding: ThinkingBinding,
    /// Whether a declined request is answered by another model.
    pub refusal_fallback: RefusalFallback,
    /// How long the cache entries the request writes live.
    pub cache_ttl: CacheTtl,
    /// The model's output cap, when its metadata names one.
    pub model_max_tokens: Option<u32>,
    /// Whether the model has the API's tool search, so rarely used tools can be sent deferred.
    /// When false every tool is sent loaded.
    pub tool_search: bool,
    /// Whether saved thinking is sent back. False on the one retry after the
    /// API refused a thinking block outright.
    ///
    /// That retry edits what was already sent, on purpose: it loses the cache
    /// and every earlier thinking block, but the history as sent cannot be
    /// answered at all, and resending it unchanged would be refused again.
    pub replay_thinking: bool,
}

/// One encoded request and what its headers must say.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EncodedRequest {
    /// The JSON body.
    pub body: String,
    /// Beta names the body depends on.
    pub betas: Vec<&'static str>,
    /// Whether the body sends back any saved thinking.
    pub carries_thinking: bool,
}

/// Why one Anthropic Messages protocol operation failed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum AnthropicMessagesProtocolError {
    /// Validation this route shares with the chat-completions route refused.
    #[error(transparent)]
    Request(#[from] ChatCompletionsProtocolError),
    /// A tool name holds a character the API does not accept.
    #[error("tool name is not valid for the anthropic messages api")]
    UnportableToolName,
    /// The conversation does not start and end with a user message.
    #[error("anthropic messages need a user message first and last")]
    PromptNotUserBounded,
    /// The stream reducer rejected the response.
    #[error(transparent)]
    Stream(#[from] AnthropicReducerError),
}

type Encode<T> = Result<T, AnthropicMessagesProtocolError>;

/// Builds one Messages request body.
///
/// # Errors
///
/// Returns [`AnthropicMessagesProtocolError`] when the request asks for
/// something this route cannot send.
pub fn build_request(input: &RequestData, options: &Options) -> Encode<EncodedRequest> {
    validate_request(input, options.supports_vision)?;
    let projected = project_provider_replay(&input.messages, &options.provider);
    let messages = projected.as_deref().unwrap_or(&input.messages);
    validate_history(messages)?;
    // `none` still advertises the tools: history may hold tool blocks, and a
    // changed tool list would invalidate the cache and every thinking block.
    let advertised_choice = match &input.tool_choice {
        ToolChoice::None => &ToolChoice::Auto,
        other => other,
    };
    let functions = select_functions(&input.tools, advertised_choice)?;
    for function in &functions {
        validate_name(&function.name)?;
    }
    let projection = ToolCallProjection::new(messages).map_err(|_| ChatCompletionsProtocolError::InvalidToolCallId)?;
    let caching = input.options.provider.prompt_caching.then_some(options.cache_ttl);

    let mut request = Map::new();
    request.insert("model".to_owned(), Value::from(input.model.as_str()));
    request.insert(
        "max_tokens".to_owned(),
        Value::from(
            input
                .options
                .max_output_tokens
                .or(options.model_max_tokens)
                .unwrap_or(DEFAULT_MAX_TOKENS),
        ),
    );
    request.insert("stream".to_owned(), Value::Bool(true));

    let searching = functions.iter().any(|function| defers(input, options, &function.name));
    if !functions.is_empty() {
        let declare = |function: &Function, defer_loading: bool| {
            let (FunctionSchema::Builtin(schema) | FunctionSchema::Dynamic(schema)) = &function.schema;
            to_value(&ToolDeclaration {
                name: &function.name,
                description: &capped_description(&function.description),
                input_schema: schema,
                defer_loading,
            })
        };
        // The search tool and the loaded tools come first, so the cache breakpoint closes the
        // part of the list the model sees from the start. A deferred tool never carries one: the
        // API refuses it.
        let mut tools: Vec<Value> = Vec::with_capacity(functions.len() + 1);
        if searching {
            tools.push(to_value(&Declared {
                kind: TOOL_SEARCH_TYPE,
                name: TOOL_SEARCH_NAME,
            }));
        }
        tools.extend(
            functions
                .iter()
                .filter(|function| !defers(input, options, &function.name))
                .map(|function| declare(function, false)),
        );
        if let Some(ttl) = caching
            && let Some(last) = tools.last_mut()
        {
            mark_cached(last, ttl);
        }
        tools.extend(
            functions
                .iter()
                .filter(|function| defers(input, options, &function.name))
                .map(|function| declare(function, true)),
        );
        request.insert("tools".to_owned(), Value::Array(tools));
        if let Some(choice) = write_tool_choice(input) {
            request.insert("tool_choice".to_owned(), choice);
        }
    }

    let mut system: Vec<Value> = input
        .instructions
        .iter()
        .filter_map(Message::content)
        .filter(|text| !text.is_empty())
        .map(|kept| {
            to_value(&TextPart {
                kind: "text",
                text: kept,
            })
        })
        .collect();
    if let Some(ttl) = caching
        && let Some(last) = system.last_mut()
    {
        mark_cached(last, ttl);
    }
    if !system.is_empty() {
        request.insert("system".to_owned(), Value::Array(system));
    }

    let (written, carries_thinking, carries_fallback) =
        write_messages(messages, &projection, &input.images, options, searching)?;
    let mut betas = betas(options.thinking, options.thinking_binding, options.refusal_fallback);
    // A turn another model took over is sent back with its fallback block,
    // which the API takes only under the beta, even once the model has
    // stopped opting in.
    if carries_fallback && options.refusal_fallback != RefusalFallback::ServerDefault {
        betas.push(SERVER_SIDE_FALLBACK_BETA);
    }
    request.insert("messages".to_owned(), Value::Array(written));

    if options.refusal_fallback == RefusalFallback::ServerDefault {
        request.insert("fallbacks".to_owned(), Value::from("default"));
    }
    if options.thinking == ThinkingMode::Adaptive {
        let thinking = Thinking {
            kind: "adaptive",
            display: "summarized",
            block_binding: betas.contains(&THINKING_BINDING_BETA).then_some(BlockBinding {
                prefix_mismatch_behavior: "drop_block",
            }),
        };
        request.insert("thinking".to_owned(), to_value(&thinking));
        if let Some(effort) = &input.options.provider.reasoning {
            request.insert(
                "output_config".to_owned(),
                to_value(&OutputConfig {
                    effort: effort.as_str(),
                }),
            );
        }
    }
    if let Some(ttl) = caching {
        // The API places this breakpoint on the last cacheable block, which
        // is the conversation tail. Every breakpoint carries the same
        // lifetime: the API refuses a longer one after a shorter one.
        request.insert("cache_control".to_owned(), ephemeral(ttl));
    }
    let body =
        serde_json::to_string(&Value::Object(request)).map_err(|_| ChatCompletionsProtocolError::InvalidToolSchema)?;
    Ok(EncodedRequest {
        body,
        betas,
        carries_thinking,
    })
}

/// The beta names a request needs, which depend on the provider and the
/// model and not on the conversation.
#[must_use]
pub(crate) fn betas(thinking: ThinkingMode, binding: ThinkingBinding, fallback: RefusalFallback) -> Vec<&'static str> {
    let mut betas = Vec::new();
    // The binding control only exists on adaptive thinking.
    if thinking == ThinkingMode::Adaptive && binding == ThinkingBinding::DropMismatched {
        betas.push(THINKING_BINDING_BETA);
    }
    if fallback == RefusalFallback::ServerDefault {
        betas.push(SERVER_SIDE_FALLBACK_BETA);
    }
    betas
}

fn mark_cached(block: &mut Value, ttl: CacheTtl) {
    block["cache_control"] = ephemeral(ttl);
}

/// One function the model may call.
#[derive(Serialize)]
struct ToolDeclaration<'a> {
    name: &'a str,
    description: &'a str,
    input_schema: &'a Value,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    defer_loading: bool,
}

/// A tool the API defines, named by its type.
#[derive(Serialize)]
struct Declared {
    #[serde(rename = "type")]
    kind: &'static str,
    name: &'static str,
}

/// Whether the function named `name` is sent deferred: the model has tool search, the tool is
/// one of the rarely used ones, and the request does not name it as the one to call.
fn defers(input: &RequestData, options: &Options, name: &str) -> bool {
    options.tool_search
        && DEFERRED_TOOLS.contains(&name)
        && !matches!(&input.tool_choice, ToolChoice::Named(named) if named.as_str() == name)
}

/// Adaptive thinking, with the binding control when the route carries its beta.
#[derive(Serialize)]
struct Thinking {
    #[serde(rename = "type")]
    kind: &'static str,
    display: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    block_binding: Option<BlockBinding>,
}

#[derive(Serialize)]
struct BlockBinding {
    prefix_mismatch_behavior: &'static str,
}

#[derive(Serialize)]
struct OutputConfig<'a> {
    effort: &'a str,
}

/// A request body or tool choice that names its kind and nothing else.
#[derive(Serialize)]
struct Tagged {
    #[serde(rename = "type")]
    kind: &'static str,
}

fn ephemeral(ttl: CacheTtl) -> Value {
    to_value(&CacheControl {
        kind: "ephemeral",
        ttl: match ttl {
            CacheTtl::FiveMinutes => None,
            CacheTtl::OneHour => Some("1h"),
        },
    })
}

/// A cache breakpoint. The five-minute default is sent without a lifetime.
#[derive(Serialize)]
struct CacheControl {
    #[serde(rename = "type")]
    kind: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    ttl: Option<&'static str>,
}

#[derive(Serialize)]
struct ToolChoiceWire {
    #[serde(rename = "type")]
    kind: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    disable_parallel_tool_use: Option<bool>,
}

fn write_tool_choice(input: &RequestData) -> Option<Value> {
    match &input.tool_choice {
        ToolChoice::None => Some(to_value(&Tagged { kind: "none" })),
        // Current models refuse a forced choice, so a required or named call
        // is asked for with `auto` and checked when the answer arrives.
        ToolChoice::Auto | ToolChoice::Required | ToolChoice::Named(_) => {
            (input.options.provider.parallel_tool_calls == Some(false)).then(|| {
                to_value(&ToolChoiceWire {
                    kind: "auto",
                    disable_parallel_tool_use: Some(true),
                })
            })
        }
    }
}

fn validate_name(name: &str) -> Encode<()> {
    let portable = !name.is_empty()
        && name.len() <= MAX_NAME_BYTES
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-');
    if portable {
        Ok(())
    } else {
        Err(AnthropicMessagesProtocolError::UnportableToolName)
    }
}

/// One wire message under construction. Tool results are kept apart so they
/// lead the user message that answers an assistant turn.
struct Turn {
    role: Role,
    results: Vec<Value>,
    blocks: Vec<Value>,
}

#[derive(Serialize)]
struct TurnWire {
    role: &'static str,
    content: Vec<Value>,
}

impl Turn {
    fn finish(self) -> Value {
        let mut content = self.results;
        content.extend(self.blocks);
        to_value(&TurnWire {
            role: if self.role == Role::Assistant {
                "assistant"
            } else {
                "user"
            },
            content,
        })
    }
}

fn write_messages(
    messages: &[Message],
    projection: &ToolCallProjection,
    images: &VerifiedImages,
    options: &Options,
    searching: bool,
) -> Encode<(Vec<Value>, bool, bool)> {
    // Each saved document is parsed once, here.
    let mut saved: Vec<Option<Vec<ReplayBlock>>> = messages.iter().map(saved_blocks).collect();
    // Thinking sent back must be an unbroken run. A turn whose saved blocks
    // are gone breaks the run, so only turns after the last such turn may
    // send theirs.
    let first_faithful = if options.replay_thinking {
        messages
            .iter()
            .zip(&saved)
            .rposition(|(message, saved)| is_assistant_turn(message) && saved.is_none())
            .map_or(0, |index| index + 1)
    } else {
        messages.len()
    };

    let mut turns: Vec<Turn> = Vec::new();
    let mut carries_thinking = false;
    let mut carries_fallback = false;
    for (index, message) in messages.iter().enumerate() {
        let wire_role = if message.role() == Role::Assistant {
            Role::Assistant
        } else {
            Role::User
        };
        let mut results = Vec::new();
        let mut blocks = Vec::new();
        match message {
            Message::Assistant { tool_calls, .. } => {
                for call in tool_calls {
                    validate_name(call.name.as_str())?;
                }
                match saved[index].take() {
                    Some(saved) if !saved.is_empty() => {
                        // A saved document references its calls once each, in
                        // the order the message holds them.
                        let mut calls = tool_calls.iter();
                        for block in saved {
                            match block {
                                ReplayBlock::Thinking(value) => {
                                    if index >= first_faithful {
                                        carries_thinking = true;
                                        blocks.push(value);
                                    }
                                }
                                // Sent wherever the thinking around it is.
                                ReplayBlock::Fallback(value) => {
                                    if index >= first_faithful {
                                        carries_fallback = true;
                                        blocks.push(value);
                                    }
                                }
                                ReplayBlock::Text(value) => blocks.push(value),
                                // A search only reads as one while the request can search:
                                // without the search tool the API refuses its blocks.
                                ReplayBlock::ToolSearch(value) => {
                                    if searching {
                                        blocks.push(value);
                                    }
                                }
                                ReplayBlock::ToolUse(_) => {
                                    if let Some(call) = calls.next() {
                                        blocks.push(tool_use(call, projection)?);
                                    }
                                }
                            }
                        }
                    }
                    _ => {
                        if let Some(text) = message.content()
                            && !text.is_empty()
                        {
                            blocks.push(to_value(&TextPart { kind: "text", text }));
                        }
                        for call in tool_calls {
                            blocks.push(tool_use(call, projection)?);
                        }
                    }
                }
            }
            Message::ToolResult {
                tool_call_id,
                content,
                status,
                memory,
                ..
            } => {
                let failed = *status != ToolStatus::Success;
                // A failed result may carry text only.
                let attached = if options.supports_vision && !failed {
                    memory.as_ref().map_or(&[][..], |memory| memory.images())
                } else {
                    &[]
                };
                let body = if attached.is_empty() {
                    Value::String(if failed && content.is_empty() {
                        EMPTY_ERROR_RESULT.to_owned()
                    } else {
                        content.clone()
                    })
                } else {
                    let mut parts = Vec::with_capacity(attached.len() + 1);
                    if !content.is_empty() {
                        parts.push(to_value(&TextPart {
                            kind: "text",
                            text: content,
                        }));
                    }
                    parts.extend(attached.iter().map(|image| image_block(&image.mime_type, &image.data)));
                    Value::Array(parts)
                };
                results.push(to_value(&ToolResultBlock {
                    kind: "tool_result",
                    tool_use_id: projection.resolve(tool_call_id.as_str()),
                    content: body,
                    is_error: failed.then_some(true),
                }));
            }
            other => {
                let rendered = match other {
                    Message::ExternalObservation { observation } => Some(
                        observation
                            .render()
                            .map_err(|_| ChatCompletionsProtocolError::InvalidProviderPrompt)?,
                    ),
                    _ => None,
                };
                if let Some(text) = rendered.as_deref().or_else(|| other.content())
                    && !text.is_empty()
                {
                    blocks.push(to_value(&TextPart { kind: "text", text }));
                }
                if options.supports_vision {
                    blocks.extend(images.for_message(index).iter().map(|snapshot| {
                        image_block(
                            snapshot.media_type(),
                            &trogonai_harness_text::base64::encode(snapshot.bytes()),
                        )
                    }));
                }
            }
        }
        if results.is_empty() && blocks.is_empty() {
            continue;
        }
        match turns.last_mut() {
            Some(turn) if turn.role == wire_role => {
                turn.results.extend(results);
                turn.blocks.extend(blocks);
            }
            _ => turns.push(Turn {
                role: wire_role,
                results,
                blocks,
            }),
        }
    }
    // The API takes a conversation that opens with the user and refuses one
    // that ends with the assistant as a prefill.
    let bounded = turns.first().is_some_and(|turn| turn.role == Role::User)
        && turns.last().is_some_and(|turn| turn.role == Role::User);
    if !bounded {
        return Err(AnthropicMessagesProtocolError::PromptNotUserBounded);
    }
    Ok((
        turns.into_iter().map(Turn::finish).collect(),
        carries_thinking,
        carries_fallback,
    ))
}

fn is_assistant_turn(message: &Message) -> bool {
    matches!(message, Message::Assistant { content, tool_calls, .. }
        if content.as_ref().is_some_and(|text| !text.is_empty()) || !tool_calls.is_empty())
}

#[derive(Serialize)]
struct ToolResultBlock<'a> {
    #[serde(rename = "type")]
    kind: &'static str,
    tool_use_id: &'a str,
    content: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    is_error: Option<bool>,
}

#[derive(Serialize)]
struct ToolUseBlock<'a> {
    #[serde(rename = "type")]
    kind: &'static str,
    id: &'a str,
    name: &'a str,
    input: Value,
}

#[derive(Serialize)]
struct ImageBlock<'a> {
    #[serde(rename = "type")]
    kind: &'static str,
    source: ImageSource<'a>,
}

#[derive(Serialize)]
struct ImageSource<'a> {
    #[serde(rename = "type")]
    kind: &'static str,
    media_type: &'a str,
    data: &'a str,
}

fn tool_use(call: &ToolCall, projection: &ToolCallProjection) -> Encode<Value> {
    let input: Value = serde_json::from_str(replayed_arguments(call))
        .map_err(|_| ChatCompletionsProtocolError::InvalidToolArguments)?;
    // The API takes an object here and nothing else.
    let input = if input.is_object() {
        input
    } else {
        Value::Object(Map::new())
    };
    Ok(to_value(&ToolUseBlock {
        kind: "tool_use",
        id: projection.resolve(call.id.as_str()),
        name: call.name.as_str(),
        input,
    }))
}

fn image_block(media_type: &str, data: &str) -> Value {
    to_value(&ImageBlock {
        kind: "image",
        source: ImageSource {
            kind: "base64",
            media_type,
            data,
        },
    })
}

/// The saved blocks of an assistant message, when its replay is this route's
/// and still describes exactly the calls the message holds.
fn saved_blocks(message: &Message) -> Option<Vec<ReplayBlock>> {
    let Message::Assistant {
        tool_calls,
        provider_replay: Some(replay),
        ..
    } = message
    else {
        return None;
    };
    let document = parse_replay(&replay.parts_json).ok()?;
    document.describes(tool_calls).then_some(document.content)
}

enum ReplayBlock {
    /// A `thinking` or `redacted_thinking` block, verbatim.
    Thinking(Value),
    /// A `text` block, verbatim.
    Text(Value),
    /// A reference to one of the message's calls, by id.
    ToolUse(String),
    /// A `fallback` block, verbatim: where another model took over the
    /// turn. The API reads its position to check the thinking around it.
    Fallback(Value),
    /// A tool search the API ran, as its `server_tool_use` call or its
    /// `tool_search_tool_result`, verbatim. The result names the deferred
    /// tools the search loaded.
    ToolSearch(Value),
}

struct ReplayDocument {
    content: Vec<ReplayBlock>,
    ids: Vec<String>,
}

impl ReplayDocument {
    /// Whether the document was saved for exactly these calls, in this order.
    fn describes(&self, calls: &[ToolCall]) -> bool {
        self.ids.len() == calls.len()
            && self
                .ids
                .iter()
                .zip(calls)
                .all(|(id, call)| id == call.wire_id().as_str())
    }
}

/// Whether `parts_json` is written in this route's replay grammar.
#[must_use]
pub fn is_replay(parts_json: &str) -> bool {
    // Only the top-level keys are read: the values are skipped, not built, so
    // telling the grammars apart does not cost a second full parse.
    parts_json.len() <= ProviderReplay::MAX_BYTES
        && serde_json::from_str::<std::collections::BTreeMap<String, serde::de::IgnoredAny>>(parts_json)
            .is_ok_and(|keys| keys.contains_key(REPLAY_FIELD))
}

fn parse_replay(raw: &str) -> Result<ReplayDocument, ChatCompletionsProtocolError> {
    const INVALID: ChatCompletionsProtocolError = ChatCompletionsProtocolError::InvalidProviderState;
    if raw.len() > ProviderReplay::MAX_BYTES {
        return Err(ChatCompletionsProtocolError::ReplayTooLarge);
    }
    check_json_depth(raw)?;
    let Ok(Value::Object(mut fields)) = serde_json::from_str::<Value>(raw) else {
        return Err(INVALID);
    };
    if fields.len() != 2 {
        return Err(INVALID);
    }
    let Some(Value::Array(raw_ids)) = fields.remove(ASSOCIATION_FIELD) else {
        return Err(INVALID);
    };
    if raw_ids.len() > MAX_SELECTED_TOOLS {
        return Err(INVALID);
    }
    let mut ids = Vec::with_capacity(raw_ids.len());
    for id in raw_ids {
        let Value::String(id) = id else {
            return Err(INVALID);
        };
        if id.is_empty() || id.len() > 256 || ids.contains(&id) {
            return Err(INVALID);
        }
        ids.push(id);
    }
    let Some(Value::Object(mut body)) = fields.remove(REPLAY_FIELD) else {
        return Err(INVALID);
    };
    let Some(Value::Array(blocks)) = body.remove("content") else {
        return Err(INVALID);
    };
    if !body.is_empty() {
        return Err(INVALID);
    }
    let mut content = Vec::with_capacity(blocks.len());
    let mut referenced = 0usize;
    for block in blocks {
        let kind = block.get("type").and_then(Value::as_str).ok_or(INVALID)?;
        let text_field = |name: &str| block.get(name).is_some_and(Value::is_string);
        content.push(match kind {
            "thinking" if text_field("thinking") && text_field("signature") => ReplayBlock::Thinking(block),
            "redacted_thinking" if text_field("data") => ReplayBlock::Thinking(block),
            "text" if text_field("text") => ReplayBlock::Text(block),
            // Kept as the API sent it, as the reducer saved it.
            "fallback" => ReplayBlock::Fallback(block),
            "server_tool_use" if text_field("id") && text_field("name") => ReplayBlock::ToolSearch(block),
            "tool_search_tool_result" if text_field("tool_use_id") => ReplayBlock::ToolSearch(block),
            "tool_use" => {
                let id = block.get("id").and_then(Value::as_str).ok_or(INVALID)?;
                // References appear once each, in the order the calls were made.
                if ids.get(referenced).map(String::as_str) != Some(id) {
                    return Err(INVALID);
                }
                referenced += 1;
                ReplayBlock::ToolUse(id.to_owned())
            }
            _ => return Err(INVALID),
        });
    }
    // An empty document only records that the turn had nothing to save.
    if !content.is_empty() && referenced != ids.len() {
        return Err(INVALID);
    }
    Ok(ReplayDocument { content, ids })
}

/// Keeps the parts of a saved turn that the calls still present can use.
///
/// # Errors
///
/// Returns [`ChatCompletionsProtocolError`] when the document is oversized or
/// is not in this route's grammar.
pub fn project_replay(
    replay: Option<&ProviderReplay>,
    calls: &[ToolCall],
    include_text: bool,
    include_reasoning: bool,
) -> Result<Option<ProviderReplay>, ChatCompletionsProtocolError> {
    let Some(source) = replay else {
        return Ok(None);
    };
    if !include_reasoning {
        return Ok(None);
    }
    let document = parse_replay(&source.parts_json)?;
    let unchanged = document.describes(calls);
    if unchanged && (include_text || document.content.is_empty()) {
        return Ok(Some(source.clone()));
    }
    // The calls must be the saved ones, in order, with some removed.
    let mut saved = document.ids.iter();
    let subset = calls.iter().all(|call| saved.any(|id| id == call.wire_id().as_str()));
    if !subset {
        return Ok(None);
    }
    let kept: Vec<Value> = document
        .content
        .into_iter()
        .filter_map(|block| match block {
            ReplayBlock::Thinking(value) | ReplayBlock::Fallback(value) | ReplayBlock::ToolSearch(value) => Some(value),
            ReplayBlock::Text(value) => include_text.then_some(value),
            ReplayBlock::ToolUse(id) => calls.iter().any(|call| call.wire_id().as_str() == id).then(|| {
                to_value(&ToolUseReference {
                    kind: "tool_use",
                    id: &id,
                })
            }),
        })
        .collect();
    let ids: Vec<String> = calls.iter().map(|call| call.wire_id().as_str().to_owned()).collect();
    Ok(Some(ProviderReplay {
        source: source.source.clone(),
        parts_json: write_replay(kept, &ids),
    }))
}
