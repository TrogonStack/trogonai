//! OpenAI Responses transport for configured providers.
//!
//! The direct Codex and Grok routes speak the same API, and this module reuses
//! their input writer and stream reducer. What it does not reuse is their body
//! writer: that one carries choices made for those products (a low verbosity,
//! a priority tier for fast mode, `minimal` effort sent as `low`), and a
//! provider a person declares is sent only what the API needs to run a turn.

use std::borrow::Cow;

use serde::Serialize;
use serde_json::{Map, Value};
use trogonai_harness_contracts::provider::{RequestData, ToolChoice};
use trogonai_harness_contracts::schema::{capped_description, capped_schema_descriptions};
use trogonai_harness_host::cancel::CancelToken;
use trogonai_harness_host::http::{HttpRequest, HttpTransport};
use trogonai_harness_types::chat::Message;
use trogonai_harness_types::provider::{ProviderId, ProviderSelection};
use trogonai_harness_types::{ProviderReplay, project_provider_replay};

use crate::chat_completions_protocol::{
    ChatCompletionsProtocolError, FunctionSchema, select_functions, validate_history_with_imports, validate_request,
};
use crate::chat_stream_types::{
    ChatStreamError, ChatStreamFailure, ConfiguredProviderSpec, ConfiguredStreamTiming, OpenChatStream,
    caller_deadline, chat_authorized, head_deadline,
};
use crate::openai_responses_error::OpenaiResponsesProtocolError;
use crate::refusal::read_refusal;
use crate::responses_protocol::{ReplayLimits, write_input_with_options, write_tool_choice};
use crate::responses_request::merge_instructions;
use crate::responses_turn::{ResponsesTurn, framing_limits};
use crate::stream_decode::{ProtocolReducer, bounded, decode_with};
use crate::stream_failure::refusal_kind;
use crate::wire::{ReasoningRequest, to_value};

/// The conversation's input items, opened by the instructions as a `developer` message.
///
/// The top-level `instructions` field is not part of the cached prompt prefix on newer
/// models: GPT-6.2 and later append it after `input` and bill it uncached on every
/// request, so a long system prompt sent that way is paid in full on every turn. Sent as
/// the first input item, it heads the prefix the provider caches, ahead of the
/// conversation that grows behind it.
fn with_instructions_first(instructions: String, mut input: Value) -> Value {
    if let Value::Array(items) = &mut input
        && !instructions.is_empty()
    {
        items.insert(
            0,
            to_value(&DeveloperItem {
                role: "developer",
                content: &instructions,
            }),
        );
    }
    input
}

/// The instructions as the first input item.
#[derive(Serialize)]
struct DeveloperItem<'a> {
    role: &'static str,
    content: &'a str,
}

/// Whether `parts_json` is written in this route's replay grammar: a
/// top-level array of Responses output items.
///
/// The other configured grammars are objects, so the outermost token tells
/// them apart, and the items themselves are skipped rather than built.
#[must_use]
pub(crate) fn is_replay(parts_json: &str) -> bool {
    parts_json.len() <= ProviderReplay::MAX_BYTES
        && serde_json::from_str::<Vec<serde::de::IgnoredAny>>(parts_json).is_ok()
}

/// Encodes one request body for the provider `provider_id` names.
///
/// # Errors
///
/// Returns [`OpenaiResponsesProtocolError`] when the request asks for
/// something this route cannot send.
pub(crate) fn encode(
    spec: &ConfiguredProviderSpec,
    provider_id: ProviderId,
    input: &RequestData,
) -> Result<String, OpenaiResponsesProtocolError> {
    // The API caches prompt prefixes on its own and has no breakpoint field.
    if input.options.provider.prompt_caching {
        return Err(ChatCompletionsProtocolError::UnsupportedProviderOption.into());
    }
    let supports_vision = spec
        .model(input.model.as_str())
        .and_then(|model| model.supports_vision)
        .unwrap_or(false);
    validate_request(input, supports_vision)?;
    if !supports_vision
        && input.messages.iter().any(|message| {
            matches!(message, Message::ToolResult { status, content, memory: Some(memory), .. }
            if !memory.images().is_empty() && !crate::tool_result::is_denied(*status, content))
        })
    {
        return Err(ChatCompletionsProtocolError::UnsupportedVision.into());
    }
    let messages = project_messages(
        &input.messages,
        &ProviderSelection {
            provider: provider_id,
            model: input.model.clone(),
        },
    );
    validate_history_with_imports(&messages, &input.options.provider.imported_calls)?;
    // `none` still advertises the tools, as the Messages route does: history
    // may hold calls to them, and a changed tool list breaks the cached
    // prefix.
    let advertised_choice = match &input.tool_choice {
        ToolChoice::None => &ToolChoice::Auto,
        other => other,
    };
    let functions = select_functions(&input.tools, advertised_choice)?;

    let mut body = Map::new();
    body.insert("model".to_owned(), Value::from(input.model.as_str()));
    body.insert(
        "input".to_owned(),
        with_instructions_first(
            merge_instructions(&input.instructions),
            write_input_with_options(
                &messages,
                ReplayLimits::default(),
                input.options.provider.tool_errors,
                &input.images,
            )?,
        ),
    );
    if !functions.is_empty() {
        let tools: Vec<Value> = functions
            .iter()
            .map(|function| {
                let (FunctionSchema::Builtin(schema) | FunctionSchema::Dynamic(schema)) = &function.schema;
                let mut tool = Map::new();
                tool.insert("type".to_owned(), Value::from("function"));
                tool.insert("name".to_owned(), Value::from(function.name.as_str()));
                if !function.description.is_empty() {
                    tool.insert(
                        "description".to_owned(),
                        Value::from(capped_description(&function.description)),
                    );
                }
                tool.insert("parameters".to_owned(), capped_schema_descriptions(schema).into_owned());
                tool.insert("strict".to_owned(), Value::from(false));
                Value::Object(tool)
            })
            .collect();
        let count = tools.len();
        body.insert("tools".to_owned(), Value::Array(tools));
        if let Some(choice) = write_tool_choice(input.tool_choice.clone(), count) {
            body.insert("tool_choice".to_owned(), choice);
        }
        if let Some(parallel) = input.options.provider.parallel_tool_calls {
            body.insert("parallel_tool_calls".to_owned(), Value::from(parallel));
        }
    }
    if let Some(effort) = &input.options.provider.reasoning {
        // The level is sent as the model's metadata names it: the person
        // listed the levels this provider accepts.
        body.insert(
            "reasoning".to_owned(),
            to_value(&ReasoningRequest {
                effort: effort.as_str(),
                summary: "auto",
            }),
        );
        // With nothing stored server-side, reasoning reaches the next turn
        // only as the encrypted copy the response carries. It is asked for
        // only when reasoning is, because a model that does not reason may
        // refuse the field.
        body.insert("include".to_owned(), Value::from(vec!["reasoning.encrypted_content"]));
    }
    if let Some(limit) = input.options.max_output_tokens {
        body.insert("max_output_tokens".to_owned(), Value::from(limit));
    }
    // Every turn sends the whole conversation, so the provider is asked to
    // keep nothing.
    body.insert("store".to_owned(), Value::from(false));
    body.insert("stream".to_owned(), Value::from(true));
    serde_json::to_string(&Value::Object(body)).map_err(|_| ChatCompletionsProtocolError::InvalidToolSchema.into())
}

/// The conversation as this route sends it.
///
/// Replay saved on another route, or on this provider before its binding
/// changed, is dropped: its items name state only that route can read. So is
/// a document this route did not write. Permission feedback is said as the
/// user, which is how the chat-completions route sends it too.
fn project_messages<'a>(messages: &'a [Message], source: &ProviderSelection) -> Cow<'a, [Message]> {
    let mut projected = match project_provider_replay(messages, source) {
        Some(owned) => Cow::Owned(owned),
        None => Cow::Borrowed(messages),
    };
    for index in 0..projected.len() {
        let foreign = projected[index]
            .provider_replay()
            .is_some_and(|replay| !is_replay(&replay.parts_json));
        let feedback = matches!(projected[index], Message::PermissionFeedback { .. });
        if !foreign && !feedback {
            continue;
        }
        let message = &mut projected.to_mut()[index];
        match message {
            Message::Assistant { provider_replay, .. } => *provider_replay = None,
            Message::PermissionFeedback { content, .. } => {
                *message = Message::User {
                    content: std::mem::take(content),
                    images: Vec::new(),
                };
            }
            _ => {}
        }
    }
    projected
}

/// Sends one turn and opens its event stream.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn open<T: HttpTransport>(
    transport: &T,
    timing: &ConfiguredStreamTiming,
    spec: &ConfiguredProviderSpec,
    provider_id: ProviderId,
    input: &RequestData,
    payload: Option<&str>,
    credential: Option<&str>,
    session: Option<(&str, &str)>,
    cancel: &CancelToken,
    content_capture_limit: Option<usize>,
) -> Result<OpenChatStream, ChatStreamError> {
    let body = match payload {
        Some(payload) => payload.to_owned(),
        None => encode(spec, provider_id, input)?,
    };
    if cancel.is_cancelled() {
        return Err(ChatStreamError::Cancelled);
    }
    let mut http = chat_authorized(
        HttpRequest::post_json(spec.responses_url(), body).header("accept", "text/event-stream"),
        credential,
    );
    if let Some((name, value)) = session {
        http = http.header(name, value);
    }
    let caller_deadline = caller_deadline(timing, input);
    let response = bounded(
        timing,
        cancel,
        head_deadline(timing, caller_deadline),
        transport.send(http),
    )
    .await??;
    if !response.is_success() {
        let refusal = read_refusal(timing, cancel, caller_deadline, response).await?;
        return Ok(OpenChatStream::Refused(ChatStreamFailure {
            kind: refusal_kind(refusal.status, &refusal.raw),
            refused_with: Some(refusal.status),
            detail: refusal.redacted(credential),
            retry_after_seconds: refusal.retry_after_seconds,
        }));
    }
    Ok(OpenChatStream::Streaming(decode_with(
        response.body,
        ProtocolReducer::Responses(ResponsesTurn::new(content_capture_limit, credential)),
        framing_limits(content_capture_limit),
        cancel.clone(),
        timing.clone(),
        caller_deadline,
        credential,
    )))
}
