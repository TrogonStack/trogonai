//! The payload shapes an ACP protocol version 1 client is sent, rendered as
//! the bytes it expects.
//!
//! Session and turn code says what happened with a [`crate::wire::Update`]
//! and [`update`] spells it; the builders it calls are not for use outside
//! this crate.
//!
//! Every function here returns one JSON value as text rather than writing into
//! a shared buffer, because each is composed into a larger frame by its caller
//! and the composition is easier to read when the pieces are values.

pub mod requests;

use std::fmt::Write as _;

use serde::Serialize;
use trogonai_harness_text::base64;
use trogonai_harness_types::{
    ModelRecoveryAction, ModelRecoveryCause, ModelRecoveryRequiredAction, ProviderUsage, RouteRecoveryKind,
    RouteRecoveryStatus, RouteRecoveryUnsafeReason, ToolCallId,
};

use crate::wire::{
    AcpMethod, ConfigCategory, ConfigChoice, ConfigOption, ModeSummary, NoticeSeverity, PermissionOption,
    PermissionPrompt, ProtocolVersion, SessionMethods, SessionSetup, SessionSummary, SlashCommand, StopReason,
    ToolCallKind, ToolCallMeta, ToolCallStatus, Update,
};

/// Whether a protocol version 1 client can call `method`: every method this
/// agent answers, because version 1 is the revision they were written for.
///
/// The match names each method so that adding one makes this revision say
/// whether it has it.
pub(crate) const fn defines(method: AcpMethod) -> bool {
    match method {
        AcpMethod::RequestCancel
        | AcpMethod::Initialize
        | AcpMethod::SessionCancel
        | AcpMethod::SessionNew
        | AcpMethod::SessionLoad
        | AcpMethod::SessionResume
        | AcpMethod::SessionClose
        | AcpMethod::SessionList
        | AcpMethod::SessionStatus
        | AcpMethod::SessionRemove
        | AcpMethod::SessionPrompt
        | AcpMethod::SessionSetConfigOption
        | AcpMethod::SessionSetMode
        | AcpMethod::LibtrogonaiCheckpoint
        | AcpMethod::LibtrogonaiRestore
        | AcpMethod::LibtrogonaiSteer
        | AcpMethod::LibtrogonaiFork
        | AcpMethod::LibtrogonaiNew
        | AcpMethod::LibtrogonaiWake
        | AcpMethod::Unknown => true,
    }
}

/// Renders a string as JSON, quotes and escapes included.
pub(crate) fn quoted(text: &str) -> String {
    serde_json::Value::String(text.to_owned()).to_string()
}

/// The `stopReason` a version 1 client is sent.
///
/// These are the ACP v1 names, which differ from the variants': a client
/// built on the published schema rejects a prompt reply carrying any
/// other string.
#[must_use]
pub(crate) const fn stop_reason_wire_name(reason: StopReason) -> &'static str {
    match reason {
        StopReason::EndTurn => "end_turn",
        StopReason::MaxOutputTokens => "max_tokens",
        StopReason::MaxModelTurns => "max_turn_requests",
        StopReason::Refused => "refusal",
        StopReason::Cancelled => "cancelled",
    }
}

/// The tool call `kind` a version 1 client is sent.
#[must_use]
pub(crate) const fn tool_call_kind_wire_name(kind: ToolCallKind) -> &'static str {
    match kind {
        ToolCallKind::Read => "read",
        ToolCallKind::Edit => "edit",
        ToolCallKind::Delete => "delete",
        ToolCallKind::Move => "move",
        ToolCallKind::Search => "search",
        ToolCallKind::Execute => "execute",
        ToolCallKind::Think => "think",
        ToolCallKind::Fetch => "fetch",
        ToolCallKind::Other => "other",
    }
}

/// The tool call `status` a version 1 client is sent.
#[must_use]
pub(crate) const fn tool_call_status_wire_name(status: ToolCallStatus) -> &'static str {
    match status {
        ToolCallStatus::Pending => "pending",
        ToolCallStatus::InProgress => "in_progress",
        ToolCallStatus::Completed => "completed",
        ToolCallStatus::Failed => "failed",
    }
}

/// The notice `severity` a version 1 client is sent.
#[must_use]
pub(crate) const fn notice_severity_wire_name(severity: NoticeSeverity) -> &'static str {
    match severity {
        NoticeSeverity::Info => "info",
    }
}

/// One update, as the `update` member a version 1 client is sent.
#[must_use]
pub fn update(update: &Update<'_>) -> String {
    match *update {
        Update::AgentMessageChunk { message_id, text } => agent_message_chunk(message_id, text),
        Update::AgentThoughtChunk { message_id, text } => agent_thought_chunk(message_id, text),
        Update::UserMessageChunk { message_id, text } => user_message_chunk(message_id, text),
        Update::Notice { severity, title } => notice(severity, title),
        Update::ToolCallAnnounced {
            tool_call_id,
            name,
            title,
            kind,
            status,
            raw_input,
            meta,
        } => tool_call(tool_call_id, name, title, kind, status, raw_input, meta),
        Update::ToolCallChanged {
            tool_call_id,
            status,
            content_text,
            command_result_json,
        } => tool_call_update(tool_call_id, status, content_text, command_result_json),
        Update::AvailableCommands { commands } => available_commands_update(&slash_commands(commands).to_string()),
        Update::SessionInfo { title, updated_at } => session_info_update(title, updated_at),
        Update::Usage { used, size } => usage_update(used, size),
        Update::ModelRecovery { status, durable } => model_recovery_info_update(status, durable),
    }
}

/// Wraps one update in the session it belongs to.
#[must_use]
pub(crate) fn session_update(session_id: &str, update_json: &str) -> String {
    format!("{{\"sessionId\":{},\"update\":{update_json}}}", quoted(session_id))
}

/// A piece of what the model is saying.
#[must_use]
pub(crate) fn agent_message_chunk(message_id: &str, text: &str) -> String {
    text_chunk("agent_message_chunk", message_id, text)
}

/// An ACP v1 Session Notice: shown to the person, never part of the
/// session's history. Only for a client that advertised `session.notices`.
#[must_use]
pub(crate) fn notice(severity: NoticeSeverity, title: &str) -> String {
    format!(
        "{{\"sessionUpdate\":\"notice\",\"severity\":{},\"title\":{}}}",
        quoted(notice_severity_wire_name(severity)),
        quoted(title)
    )
}

/// A piece of what the model is thinking, when the client shows thoughts apart
/// from the answer, under the thought it belongs to.
#[must_use]
pub(crate) fn agent_thought_chunk(message_id: &str, text: &str) -> String {
    text_chunk("agent_thought_chunk", message_id, text)
}

/// A piece of what the person said, echoed back so the client can show it.
#[must_use]
pub(crate) fn user_message_chunk(message_id: &str, text: &str) -> String {
    text_chunk("user_message_chunk", message_id, text)
}

/// A piece of text under the message it belongs to. Both versions name the
/// message on every chunk, thoughts included.
pub(crate) fn text_chunk(kind: &str, message_id: &str, text: &str) -> String {
    format!(
        "{{\"sessionUpdate\":{},\"messageId\":{},\"content\":{{\"type\":\"text\",\"text\":{}}}}}",
        quoted(kind),
        quoted(message_id),
        quoted(text)
    )
}

/// An image the person attached, echoed back as a base64 message chunk.
#[must_use]
pub fn user_image_chunk(message_id: &str, media_type: &str, bytes: &[u8]) -> String {
    format!(
        "{{\"sessionUpdate\":\"user_message_chunk\",\"messageId\":{},\"content\":{{\"type\":\"image\",\"data\":\"{}\",\"mimeType\":{}}}}}",
        quoted(message_id),
        base64::encode(bytes),
        quoted(media_type),
    )
}

/// Writes `"parentToolCallId":...` for a call a child session made.
pub(crate) fn write_parent_tool_call_id(out: &mut String, parent: &ToolCallId) {
    out.push_str("\"parentToolCallId\":");
    out.push_str(&quoted(parent.as_str()));
}

fn write_tool_call_meta(out: &mut String, meta: &ToolCallMeta) {
    out.push_str(",\"_meta\":{\"trogonai\":{\"toolCall\":");
    out.push_str(&tool_call_meta_value(meta));
    out.push_str("}}");
}

/// What this agent says about a tool call beyond the protocol, as the JSON
/// object every revision carries under its own `_meta` key.
pub(super) fn tool_call_meta_value(meta: &ToolCallMeta) -> String {
    let mut out = String::from("{\"internal\":");
    out.push_str(if meta.internal { "true" } else { "false" });
    if let Some(mcp) = &meta.mcp {
        out.push_str(",\"mcp\":{\"server\":");
        out.push_str(&quoted(&mcp.server));
        out.push_str(",\"tool\":");
        out.push_str(&quoted(&mcp.tool));
        out.push('}');
    }
    if let Some(parent) = &meta.parent_tool_call_id {
        out.push(',');
        write_parent_tool_call_id(&mut out, parent);
    }
    out.push('}');
    out
}

/// Announces a tool call.
#[must_use]
pub(crate) fn tool_call(
    tool_call_id: &str,
    name: &str,
    title: &str,
    kind: ToolCallKind,
    status: ToolCallStatus,
    raw_input: Option<&serde_json::Value>,
    meta: &ToolCallMeta,
) -> String {
    let mut out = format!(
        "{{\"sessionUpdate\":\"tool_call\",\"toolCallId\":{},\"name\":{},\"title\":{},\"kind\":{},\"status\":{}",
        quoted(tool_call_id),
        quoted(name),
        quoted(title),
        quoted(tool_call_kind_wire_name(kind)),
        quoted(tool_call_status_wire_name(status)),
    );
    if let Some(value) = raw_input {
        out.push_str(",\"rawInput\":");
        out.push_str(&value.to_string());
    }
    write_tool_call_meta(&mut out, meta);
    out.push('}');
    out
}

/// Reports where a tool call has got to, and what it produced so far.
///
/// `command_result_json`, when present, is the structured record of a command
/// that ran, which a client can render as something other than a wall of text.
/// It rides in `_meta.trogonai.commandResult`: ACP v1 forbids a custom member
/// at the root of a type the protocol defines.
#[must_use]
pub(crate) fn tool_call_update(
    tool_call_id: &str,
    status: ToolCallStatus,
    content_text: Option<&str>,
    command_result_json: Option<&str>,
) -> String {
    let mut out = format!(
        "{{\"sessionUpdate\":\"tool_call_update\",\"toolCallId\":{},\"status\":{}",
        quoted(tool_call_id),
        quoted(tool_call_status_wire_name(status)),
    );
    if let Some(text) = content_text {
        out.push_str(",\"content\":[{\"type\":\"content\",\"content\":{\"type\":\"text\",\"text\":");
        out.push_str(&quoted(text));
        out.push_str("}}]");
    }
    if let Some(json) = command_result_json {
        out.push_str(",\"_meta\":{\"trogonai\":{\"commandResult\":");
        out.push_str(json);
        out.push_str("}}");
    }
    out.push('}');
    out
}

/// What this agent tells a client it can do, on the first frame of a session.
#[must_use]
pub fn initialize_response(app_version: &str, image_prompts: bool, methods: SessionMethods) -> String {
    // An absent member is how the protocol says a session method is not
    // offered, so an unoffered one is left out rather than written as null.
    let offered: Vec<&str> = [
        (methods.status, "\"status\":{}"),
        (methods.list, "\"list\":{}"),
        (methods.resume, "\"resume\":{}"),
        (methods.close, "\"close\":{}"),
    ]
    .into_iter()
    .filter_map(|(answers, member)| answers.then_some(member))
    .collect();
    format!(
        concat!(
            "{{\"protocolVersion\":{},\"agentCapabilities\":{{",
            "\"loadSession\":{},",
            "\"promptCapabilities\":{{\"image\":{},\"audio\":false,\"embeddedContext\":true}},",
            "\"mcpCapabilities\":{{\"http\":true,\"sse\":true}},",
            "\"sessionCapabilities\":{{{}}}",
            "}},\"agentInfo\":{{\"name\":\"trogonai\",\"title\":\"trogonai\",\"version\":{}}},",
            "\"authMethods\":[]}}",
        ),
        ProtocolVersion::V1.number(),
        methods.load,
        if image_prompts { "true" } else { "false" },
        offered.join(","),
        quoted(app_version),
    )
}

/// The answer to a prompt: why it stopped, and whichever usage halves the
/// provider reported when it reported any.
///
/// The counts ride in ACP's draft `usage` member when the provider reported
/// both halves it requires, which is what clients such as Zed and T3 Code
/// read, and always in `_meta.trogonai.usage`, which also keeps a partial
/// report the draft member cannot hold.
#[must_use]
pub(crate) fn prompt_response(reason: StopReason, usage: Option<ProviderUsage>) -> String {
    let reason = quoted(stop_reason_wire_name(reason));
    let Some(usage) = usage else {
        return format!("{{\"stopReason\":{reason}}}");
    };
    format!(
        "{{\"stopReason\":{reason}{},\"_meta\":{{\"trogonai\":{{\"usage\":{}}}}}}}",
        spec_usage_member(usage),
        usage_value(usage)
    )
}

/// The `,"usage":{...}` member ACP's draft (`unstable_end_turn_token_usage`)
/// puts on a turn's end in every revision, or nothing when the provider left
/// out the input or output count the draft requires: a missing count is not a
/// zero.
///
/// The draft's total is the sum of its token types, so its `inputTokens` is
/// the uncached prompt alone, beside the cache counts, as the reference ACP
/// agents send it. The runtime's input count holds the whole prompt, cached
/// or not, so the cache counts come off it here and the total is the
/// runtime's input plus output. Thought tokens stay a part of the output, as
/// the runtime and those agents both count them.
pub(super) fn spec_usage_member(usage: ProviderUsage) -> String {
    let (Some(input), Some(output)) = (usage.input_tokens, usage.output_tokens) else {
        return String::new();
    };
    let uncached = input
        .saturating_sub(usage.cache_read_tokens.unwrap_or(0))
        .saturating_sub(usage.cache_write_tokens.unwrap_or(0));
    let counts = counts_object(&[
        ("totalTokens", Some(input.saturating_add(output))),
        ("inputTokens", Some(uncached)),
        ("outputTokens", Some(output)),
        ("thoughtTokens", usage.reasoning_tokens),
        ("cachedReadTokens", usage.cache_read_tokens),
        ("cachedWriteTokens", usage.cache_write_tokens),
    ]);
    format!(",\"usage\":{counts}")
}

/// Whichever usage halves the provider reported, as the JSON object every
/// revision carries under its own `_meta` key. A half it did not report is
/// left out rather than written as zero.
pub(super) fn usage_value(usage: ProviderUsage) -> String {
    counts_object(&[
        ("inputTokens", usage.input_tokens),
        ("outputTokens", usage.output_tokens),
        ("cacheReadTokens", usage.cache_read_tokens),
        ("cacheWriteTokens", usage.cache_write_tokens),
        ("reasoningTokens", usage.reasoning_tokens),
    ])
}

/// A JSON object of the named counts that are present, in order.
fn counts_object(counts: &[(&str, Option<u64>)]) -> String {
    let mut out = String::from("{");
    for &(name, value) in counts {
        let Some(value) = value else {
            continue;
        };
        if out.len() > 1 {
            out.push(',');
        }
        out.push_str(&quoted(name));
        let _ = write!(out, ":{value}");
    }
    out.push('}');
    out
}

/// The `params` of the `session/request_permission` request that asks about
/// `prompt`.
///
/// The call is described as `pending` because that is what it is: the answer
/// to this question is what decides whether it ever runs.
#[must_use]
pub(crate) fn permission_request_params(prompt: &PermissionPrompt<'_>) -> String {
    let mut out = format!(
        concat!(
            "{{\"sessionId\":{},\"toolCall\":{{\"toolCallId\":{},\"title\":{},",
            "\"kind\":{},\"status\":{},\"rawInput\":"
        ),
        quoted(prompt.session_id.as_str()),
        quoted(prompt.tool_call_id.as_str()),
        quoted(prompt.title),
        quoted(tool_call_kind_wire_name(prompt.kind)),
        quoted(tool_call_status_wire_name(ToolCallStatus::Pending)),
    );
    out.push_str(prompt.raw_input_json);
    write_permission_content(&mut out, prompt.content_text);
    if let Some(parent) = prompt.parent_tool_call_id {
        // The question can be read without the card announced before it,
        // so it says for itself that a child is asking.
        out.push_str(",\"_meta\":{\"trogonai\":{\"toolCall\":{");
        write_parent_tool_call_id(&mut out, parent);
        out.push_str("}}}");
    }
    out.push_str("},\"options\":[");
    for (position, option) in PermissionOption::OFFERED.iter().enumerate() {
        if position > 0 {
            out.push(',');
        }
        let _ = write!(
            out,
            "{{\"optionId\":{},\"name\":{},\"kind\":{}}}",
            quoted(option.option_id()),
            quoted(option.name()),
            quoted(option.kind()),
        );
    }
    out.push_str("]}");
    out
}

/// Writes what else a person should read as the tool call's text content.
pub(super) fn write_permission_content(out: &mut String, content_text: Option<&str>) {
    if let Some(text) = content_text {
        out.push_str(",\"content\":[{\"type\":\"content\",\"content\":{\"type\":\"text\",\"text\":");
        out.push_str(&quoted(text));
        out.push_str("}}]");
    }
}

/// The `category` a version 1 client is sent for a configuration option.
pub(super) const fn config_category_wire_name(category: ConfigCategory) -> &'static str {
    match category {
        ConfigCategory::Model => "model",
        ConfigCategory::Mode => "mode",
        ConfigCategory::ThoughtLevel => "thought_level",
        ConfigCategory::Other => "other",
    }
}

/// Serializes a wire struct. The structs here hold only strings and nested
/// structs, which always serialize.
fn to_json<T: Serialize + ?Sized>(value: &T) -> serde_json::Value {
    serde_json::to_value(value).unwrap_or_default()
}

#[derive(Serialize)]
struct ChoiceWire<'a> {
    value: &'a str,
    name: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    description: Option<&'a str>,
    #[serde(rename = "_meta", skip_serializing_if = "Option::is_none")]
    meta: Option<ChoiceMeta<'a>>,
}

#[derive(Serialize)]
struct ChoiceMeta<'a> {
    trogonai: PermissionModeMeta<'a>,
}

#[derive(Serialize)]
struct PermissionModeMeta<'a> {
    #[serde(rename = "permissionMode")]
    permission_mode: &'a str,
}

fn config_choice(choice: &ConfigChoice) -> ChoiceWire<'_> {
    ChoiceWire {
        value: &choice.value,
        name: &choice.name,
        description: choice.description.as_deref(),
        meta: choice.permission_mode.as_deref().map(|permission_mode| ChoiceMeta {
            trogonai: PermissionModeMeta { permission_mode },
        }),
    }
}

#[derive(Serialize)]
struct OptionWire<'a> {
    id: &'a str,
    name: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    description: Option<&'a str>,
    category: &'static str,
    #[serde(rename = "type")]
    kind: &'static str,
    #[serde(rename = "currentValue")]
    current_value: &'a str,
    options: Vec<ChoiceWire<'a>>,
}

/// One configuration option, as a version 1 `SessionConfigOption`.
fn option_wire(option: &ConfigOption) -> OptionWire<'_> {
    OptionWire {
        id: option.id,
        name: option.name,
        description: option.description,
        category: config_category_wire_name(option.category),
        kind: "select",
        current_value: &option.current,
        options: option.choices.iter().map(config_choice).collect(),
    }
}

/// One configuration option, as a version 1 `SessionConfigOption`.
#[cfg(test)]
#[must_use]
pub(crate) fn config_option(option: &ConfigOption) -> serde_json::Value {
    to_json(&option_wire(option))
}

#[derive(Serialize)]
struct ModeWire<'a> {
    id: &'a str,
    name: &'a str,
    description: &'a str,
}

fn mode_wires(modes: &[ModeSummary]) -> Vec<ModeWire<'_>> {
    modes
        .iter()
        .map(|mode| ModeWire {
            id: &mode.id,
            name: &mode.name,
            description: &mode.description,
        })
        .collect()
}

/// The modes a session can be in, as version 1 `SessionMode`s.
#[must_use]
pub fn modes(modes: &[ModeSummary]) -> serde_json::Value {
    to_json(&mode_wires(modes))
}

#[derive(Serialize)]
struct CommandWire<'a> {
    name: &'a str,
    description: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    input: Option<CommandInput<'a>>,
}

#[derive(Serialize)]
struct CommandInput<'a> {
    hint: &'a str,
}

/// The commands a session offers, as version 1 `AvailableCommand`s.
#[must_use]
pub(crate) fn slash_commands(commands: &[SlashCommand]) -> serde_json::Value {
    let commands: Vec<CommandWire<'_>> = commands
        .iter()
        .map(|command| CommandWire {
            name: command.name,
            description: command.description,
            input: command.input_hint.map(|hint| CommandInput { hint }),
        })
        .collect();
    to_json(&commands)
}

#[derive(Serialize)]
struct SetupWire<'a> {
    #[serde(rename = "sessionId", skip_serializing_if = "Option::is_none")]
    session_id: Option<&'a str>,
    #[serde(rename = "configOptions")]
    config_options: Vec<OptionWire<'a>>,
    modes: ModesWire<'a>,
}

#[derive(Serialize)]
struct ModesWire<'a> {
    #[serde(rename = "currentModeId")]
    current_mode_id: &'a str,
    #[serde(rename = "availableModes")]
    available_modes: Vec<ModeWire<'a>>,
}

/// The result of `session/new`, `session/load` or `session/resume`.
pub(crate) fn session_setup_response(setup: &SessionSetup<'_>) -> serde_json::Value {
    to_json(&SetupWire {
        session_id: setup.session_id,
        config_options: setup.config_options.iter().map(option_wire).collect(),
        modes: ModesWire {
            current_mode_id: setup.current_mode,
            available_modes: mode_wires(setup.modes),
        },
    })
}

#[derive(Serialize)]
struct ConfigOptionsWire<'a> {
    #[serde(rename = "configOptions")]
    config_options: Vec<OptionWire<'a>>,
}

/// The result of `session/set_config_option`.
pub(crate) fn config_options_response(options: &[ConfigOption]) -> serde_json::Value {
    to_json(&ConfigOptionsWire {
        config_options: options.iter().map(option_wire).collect(),
    })
}

#[derive(Serialize)]
struct SummaryWire<'a> {
    #[serde(rename = "sessionId")]
    session_id: &'a str,
    cwd: &'a str,
    #[serde(rename = "updatedAt")]
    updated_at: &'a str,
}

#[derive(Serialize)]
struct SessionListWire<'a> {
    sessions: Vec<SummaryWire<'a>>,
}

/// The result of `session/list`.
pub(crate) fn session_list_response(sessions: &[SessionSummary]) -> serde_json::Value {
    to_json(&SessionListWire {
        sessions: sessions
            .iter()
            .map(|session| SummaryWire {
                session_id: &session.session_id,
                cwd: &session.cwd,
                updated_at: &session.updated_at,
            })
            .collect(),
    })
}

/// Tells the client which slash commands this session now has.
#[must_use]
pub(crate) fn available_commands_update(commands_json: &str) -> String {
    format!("{{\"sessionUpdate\":\"available_commands_update\",\"availableCommands\":{commands_json}}}")
}

/// Title and last-updated time for the open session.
#[must_use]
pub(crate) fn session_info_update(title: &str, updated_at: &str) -> String {
    format!(
        "{{\"sessionUpdate\":\"session_info_update\",\"title\":{},\"updatedAt\":{}}}",
        quoted(title),
        quoted(updated_at),
    )
}

/// How much of the context window this session has used so far.
#[must_use]
pub(crate) fn usage_update(used: u64, size: u64) -> String {
    format!("{{\"sessionUpdate\":\"usage_update\",\"used\":{used},\"size\":{size}}}")
}

/// The wire predates that, so the two are spread back out here rather than anywhere a reader of
/// `trogonai-harness-types` would have to know about ACP.
const fn kind_wire_name(kind: &RouteRecoveryKind) -> &'static str {
    match kind {
        RouteRecoveryKind::AutoRetry(_) => "auto_retry",
        RouteRecoveryKind::AutoRecovered { .. } => "auto_recovered",
        RouteRecoveryKind::ManualRetryWithoutFast { .. } => "manual_retry_without_fast",
        RouteRecoveryKind::ManualRecoveredWithoutFast => "manual_recovered_without_fast",
        RouteRecoveryKind::TerminalProviderError(_) => "terminal_provider_error",
        RouteRecoveryKind::Unsafe {
            reason: RouteRecoveryUnsafeReason::AssistantOutput,
            ..
        } => "unsafe_assistant_output",
        RouteRecoveryKind::Unsafe {
            reason: RouteRecoveryUnsafeReason::ToolStart,
            ..
        } => "unsafe_tool_start",
        RouteRecoveryKind::ContentFilter { .. } => "content_filter",
    }
}

/// The cause tag, for the states that have one.
const fn cause_wire_name(cause: ModelRecoveryCause) -> &'static str {
    match cause {
        ModelRecoveryCause::NetworkInterrupted => "network_interrupted",
        ModelRecoveryCause::ConnectivityLost => "connectivity_lost",
        ModelRecoveryCause::ResponseInterrupted => "response_interrupted",
        ModelRecoveryCause::ResponseMalformed => "response_malformed",
        ModelRecoveryCause::ProviderStreamTimeout => "provider_stream_timeout",
        ModelRecoveryCause::ProviderUnavailable => "provider_unavailable",
        ModelRecoveryCause::RateLimited => "rate_limited",
        ModelRecoveryCause::SystemResumed => "system_resumed",
        ModelRecoveryCause::Authentication => "authentication",
        ModelRecoveryCause::RequestLimitReached => "request_limit_reached",
        ModelRecoveryCause::CompactionPrepared => "compaction_prepared",
    }
}

/// The action tag, for the states that have one.
const fn action_wire_name(action: ModelRecoveryAction) -> &'static str {
    match action {
        ModelRecoveryAction::RetryingRequest => "retrying_request",
        ModelRecoveryAction::ContinuingResponse => "continuing_response",
        ModelRecoveryAction::RegeneratingTool => "regenerating_tool",
        ModelRecoveryAction::ContinuingAfterTool => "continuing_after_tool",
        ModelRecoveryAction::DeliveringResponse => "delivering_response",
        ModelRecoveryAction::ReconcilingTool => "reconciling_tool",
        ModelRecoveryAction::WaitingForConnectivity => "waiting_for_connectivity",
        ModelRecoveryAction::CheckingLiveness => "checking_liveness",
        ModelRecoveryAction::Paused => "paused",
    }
}

/// The required-action tag, which every state carries.
const fn required_action_wire_name(action: ModelRecoveryRequiredAction) -> &'static str {
    match action {
        ModelRecoveryRequiredAction::None => "none",
        ModelRecoveryRequiredAction::ContinueLater => "continue_later",
        ModelRecoveryRequiredAction::InspectUncertainTool => "inspect_uncertain_tool",
        ModelRecoveryRequiredAction::ChangeRequest => "change_request",
        ModelRecoveryRequiredAction::SurfaceStall => "surface_stall",
    }
}

/// What a status says went wrong and what is being done, where the wire
/// expects two flat optional fields.
const fn cause_and_action(kind: &RouteRecoveryKind) -> (Option<ModelRecoveryCause>, Option<ModelRecoveryAction>) {
    match kind {
        RouteRecoveryKind::AutoRetry(progress) => (Some(progress.cause), Some(progress.action)),
        RouteRecoveryKind::TerminalProviderError(paused) => (Some(paused.cause), Some(ModelRecoveryAction::Paused)),
        RouteRecoveryKind::AutoRecovered { .. }
        | RouteRecoveryKind::ManualRetryWithoutFast { .. }
        | RouteRecoveryKind::ManualRecoveredWithoutFast
        | RouteRecoveryKind::Unsafe { .. }
        | RouteRecoveryKind::ContentFilter { .. } => (None, None),
    }
}

const fn recovery_action(status: &RouteRecoveryStatus) -> Option<ModelRecoveryAction> {
    match &status.kind {
        RouteRecoveryKind::AutoRetry(progress) => Some(progress.action),
        RouteRecoveryKind::TerminalProviderError(_) => Some(ModelRecoveryAction::Paused),
        RouteRecoveryKind::AutoRecovered { .. }
        | RouteRecoveryKind::ManualRetryWithoutFast { .. }
        | RouteRecoveryKind::ManualRecoveredWithoutFast
        | RouteRecoveryKind::Unsafe { .. }
        | RouteRecoveryKind::ContentFilter { .. } => None,
    }
}

/// Tells the client where the turn stands with its provider route.
///
/// A status of `None` clears whatever the client was showing, which is how a
/// turn that recovered stops looking like a turn that is still stuck.
#[must_use]
pub(crate) fn model_recovery_info_update(status: Option<&RouteRecoveryStatus>, durable: bool) -> String {
    format!(
        "{{\"sessionUpdate\":\"session_info_update\",\"_meta\":{{\"trogonai\":{{\"modelResponseRecovery\":{}}}}}}}",
        model_recovery_value(status, durable)
    )
}

/// Where model recovery stands, as the JSON value every revision carries
/// under its own `_meta` key: `null` once nothing is being recovered.
pub(super) fn model_recovery_value(status: Option<&RouteRecoveryStatus>, durable: bool) -> String {
    let Some(recovery) = status else {
        return "null".to_owned();
    };

    let state = if recovery.is_recovered() {
        "recovered"
    } else if matches!(recovery.kind, RouteRecoveryKind::TerminalProviderError(_)) {
        if recovery_action(recovery) == Some(ModelRecoveryAction::Paused) {
            "paused"
        } else {
            "failed"
        }
    } else {
        "active"
    };

    let mut out = String::from("{\"state\":");
    out.push_str(&quoted(state));
    out.push_str(",\"kind\":");
    out.push_str(&quoted(kind_wire_name(&recovery.kind)));

    let (cause, action) = cause_and_action(&recovery.kind);
    if let Some(cause) = cause {
        out.push_str(",\"cause\":");
        out.push_str(&quoted(cause_wire_name(cause)));
    }
    if let Some(action) = action {
        out.push_str(",\"action\":");
        out.push_str(&quoted(action_wire_name(action)));
    }
    if recovery.required_action != ModelRecoveryRequiredAction::None {
        out.push_str(",\"requiredAction\":");
        out.push_str(&quoted(required_action_wire_name(recovery.required_action)));
    }

    if let Some(attempt) = recovery.reported_attempt() {
        if attempt.number() != 0 {
            let _ = write!(out, ",\"attempt\":{}", attempt.number());
        }
        if attempt.limit() != 0 {
            let _ = write!(out, ",\"attemptLimit\":{}", attempt.limit());
        }
    }

    if let RouteRecoveryKind::AutoRetry(progress) = &recovery.kind {
        let seconds = progress.delay.as_secs();
        if seconds != 0 {
            let _ = write!(out, ",\"delaySeconds\":{seconds}");
        }
    }

    let _ = write!(out, ",\"durable\":{durable},\"message\":");
    out.push_str(&quoted(&recovery.label()));
    out.push('}');
    out
}

#[cfg(test)]
mod tests;
