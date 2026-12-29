//! The payload shapes an ACP protocol version 2 client is sent, rendered as
//! the bytes it expects.
//!
//! A connection settles on version 2 when the client offers it (see
//! [`crate::wire::ProtocolVersion::V2`]). The tests read every renderer back
//! with the upstream v2 schema types.
//!
//! Version 2 changes the shape of most frames, not what they say, so each
//! renderer here takes the same value the version 1 module does: an
//! [`Update`], a [`SessionSetup`], a [`PermissionPrompt`]. The exception is
//! how a turn is followed: version 2 answers a prompt once its message is
//! accepted and reports the rest as [`TurnState`]s, which version 1 has no
//! word for. Where
//! version 2 kept a version 1 name, such as a tool call's `kind`, the name is
//! taken from [`super::v1`] instead of being restated.
//!
//! This agent's own extension values ride in `_meta` under one top-level key
//! each, `trogonai/<name>`. Version 1 nests them all under `trogonai`, but
//! version 2 patches `_meta` one key at a time: a later update carrying
//! `trogonai` would replace the whole object and drop what an earlier update
//! put beside it.

mod payloads;
pub mod requests;

use trogonai_harness_types::ProviderUsage;

use crate::wire::v1::{
    config_category_wire_name, model_recovery_value, notice_severity_wire_name, quoted, spec_usage_member,
    stop_reason_wire_name, text_chunk, tool_call_kind_wire_name, tool_call_meta_value, tool_call_status_wire_name,
    usage_value,
};
use crate::wire::{
    AcpMethod, ConfigCategory, ConfigChoice, ConfigOption, PermissionOption, PermissionPrompt, ProtocolVersion,
    SessionMethods, SessionSetup, SessionSummary, SlashCommand, StopReason, ToolCallStatus, Update,
};

mod constants;
use constants::{COMMAND_RESULT_META, MODEL_RECOVERY_META, TOOL_CALL_META, USAGE_META};

/// Whether a version 2 client can call `method`.
///
/// Version 2 dropped `session/load`, whose replay became an option of
/// `session/resume`, and `session/set_mode`, since a mode is a configuration
/// option like any other. Every other method this agent answers carries over.
pub(crate) const fn defines(method: AcpMethod) -> bool {
    match method {
        AcpMethod::SessionLoad | AcpMethod::SessionSetMode => false,
        AcpMethod::RequestCancel
        | AcpMethod::Initialize
        | AcpMethod::SessionCancel
        | AcpMethod::SessionNew
        | AcpMethod::SessionResume
        | AcpMethod::SessionClose
        | AcpMethod::SessionList
        | AcpMethod::SessionStatus
        | AcpMethod::SessionRemove
        | AcpMethod::SessionPrompt
        | AcpMethod::SessionSetConfigOption
        | AcpMethod::LibtrogonaiCheckpoint
        | AcpMethod::LibtrogonaiRestore
        | AcpMethod::LibtrogonaiSteer
        | AcpMethod::LibtrogonaiFork
        | AcpMethod::LibtrogonaiNew
        | AcpMethod::LibtrogonaiWake
        | AcpMethod::Unknown => true,
    }
}

/// What this agent tells a version 2 client it can do.
///
/// Version 2 makes listing, resuming and closing sessions part of every
/// agent's baseline, so there is nothing to say about them; negotiation
/// settles on version 2 only for an arm that answers all three. A supported
/// feature is a present `{}` marker and an unsupported one is left out.
/// `authMethods` is left out too: an empty list is how version 2 says
/// `auth/login` and `auth/logout` are not offered.
#[must_use]
pub fn initialize_response(app_version: &str, image_prompts: bool) -> String {
    initialize_response_for(app_version, image_prompts, SessionMethods::ALL)
}

pub(super) fn initialize_response_for(app_version: &str, image_prompts: bool, methods: SessionMethods) -> String {
    format!(
        concat!(
            "{{\"protocolVersion\":{},",
            "\"info\":{{\"name\":\"trogonai\",\"title\":\"trogonai\",\"version\":{}}},",
            "\"capabilities\":{{\"session\":{{{}",
            "\"prompt\":{{{}\"embeddedContext\":{{}}}},",
            "\"mcp\":{{\"stdio\":{{}},\"http\":{{}}}}",
            "}}}}}}",
        ),
        ProtocolVersion::V2.number(),
        quoted(app_version),
        if methods.status { "\"status\":{}," } else { "" },
        if image_prompts { "\"image\":{}," } else { "" },
    )
}

pub(crate) fn hosted_initialize_response(
    app_version: &str,
    metadata: &impl serde::Serialize,
) -> serde_json::Result<serde_json::Value> {
    let mut result: serde_json::Value = serde_json::from_str(&initialize_response(app_version, false))?;
    // A hosted route accepts only text and the predeclared host tools.
    if let Some(session) = result["capabilities"]["session"].as_object_mut() {
        session.retain(|key, _| key == "status");
    }
    result["_meta"] = serde_json::to_value(metadata)?;
    Ok(result)
}

/// One update, as the `update` member a version 2 client is sent.
#[must_use]
pub fn update(update: &Update<'_>) -> String {
    match *update {
        Update::AgentMessageChunk { message_id, text } => text_chunk("agent_message_chunk", message_id, text),
        Update::AgentThoughtChunk { message_id, text } => text_chunk("agent_thought_chunk", message_id, text),
        Update::UserMessageChunk { message_id, text } => text_chunk("user_message_chunk", message_id, text),
        Update::Notice { severity, title } => format!(
            "{{\"sessionUpdate\":\"notice\",\"severity\":{},\"title\":{}}}",
            quoted(notice_severity_wire_name(severity)),
            quoted(title)
        ),
        Update::ToolCallAnnounced {
            tool_call_id,
            name,
            title,
            kind,
            status,
            raw_input,
            meta,
        } => {
            // Version 2 has no separate announcement: the first
            // `tool_call_update` for an id is what creates the call.
            let mut out = format!(
                "{{\"sessionUpdate\":\"tool_call_update\",\"toolCallId\":{},\"name\":{},\"title\":{},\"kind\":{},\"status\":{}",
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
            out.push_str(",\"_meta\":{");
            out.push_str(&quoted(TOOL_CALL_META));
            out.push(':');
            out.push_str(&tool_call_meta_value(meta));
            out.push_str("}}");
            out
        }
        Update::ToolCallChanged {
            tool_call_id,
            status,
            content_text,
            command_result_json,
        } => {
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
                out.push_str(",\"_meta\":{");
                out.push_str(&quoted(COMMAND_RESULT_META));
                out.push(':');
                out.push_str(json);
                out.push('}');
            }
            out.push('}');
            out
        }
        Update::AvailableCommands { commands } => format!(
            "{{\"sessionUpdate\":\"available_commands_update\",\"availableCommands\":{}}}",
            slash_commands(commands)
        ),
        Update::SessionInfo { title, updated_at } => format!(
            "{{\"sessionUpdate\":\"session_info_update\",\"title\":{},\"updatedAt\":{}}}",
            quoted(title),
            quoted(updated_at),
        ),
        Update::Usage { used, size } => {
            format!("{{\"sessionUpdate\":\"usage_update\",\"used\":{used},\"size\":{size}}}")
        }
        // A `null` value removes the key under version 2's patch rule, which
        // is what an ended recovery should do to a client's stored state.
        Update::ModelRecovery { status, durable } => format!(
            "{{\"sessionUpdate\":\"session_info_update\",\"_meta\":{{{}:{}}}}}",
            quoted(MODEL_RECOVERY_META),
            model_recovery_value(status, durable)
        ),
    }
}

/// Wraps one update in the session it belongs to: the params of a
/// `session/update` notification.
#[must_use]
pub fn session_update(session_id: &str, update_json: &str) -> String {
    format!("{{\"sessionId\":{},\"update\":{update_json}}}", quoted(session_id))
}

/// A snapshot of the foreground state, without a previous turn's result.
#[derive(serde::Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub(crate) enum ForegroundState {
    Idle,
    Running,
    RequiresAction,
}

/// Where a session's foreground work stands, as the `state_update` a version
/// 2 client follows a turn by.
///
/// Version 1 has none of these: it answers `session/prompt` when the turn
/// ends. Version 2 answers once the message is accepted and reports the rest
/// here, so the type lives with the revision that has it.
#[derive(Debug, Clone, Copy)]
pub enum TurnState<'a> {
    /// Nothing is running, with no turn's end to report: the state a session
    /// is in when it is resumed.
    Idle,
    /// A turn is running.
    Running,
    /// A turn is waiting on the person, such as for a permission answer.
    RequiresAction,
    /// The turn ended for `reason`, with whichever usage the provider reported.
    Ended {
        /// Why it ended.
        reason: StopReason,
        /// What it used, when the provider said.
        usage: Option<ProviderUsage>,
    },
    /// The turn failed after its message was accepted. Version 2 reports
    /// that as an end with the error, not as an error response.
    Failed {
        /// The JSON-RPC error code.
        code: i64,
        /// What went wrong.
        message: &'a str,
        /// What a client can act on without parsing `message`.
        data: Option<&'a crate::jsonrpc::ErrorData>,
    },
}

/// The `update` member of the `session/update` that says `state`.
#[must_use]
pub fn state_update(state: TurnState<'_>) -> String {
    match state {
        TurnState::Idle => "{\"sessionUpdate\":\"state_update\",\"state\":\"idle\"}".to_owned(),
        TurnState::Running => "{\"sessionUpdate\":\"state_update\",\"state\":\"running\"}".to_owned(),
        TurnState::RequiresAction => "{\"sessionUpdate\":\"state_update\",\"state\":\"requires_action\"}".to_owned(),
        TurnState::Ended { reason, usage } => {
            let mut out = format!(
                "{{\"sessionUpdate\":\"state_update\",\"state\":\"idle\",\"stopReason\":{}",
                quoted(stop_reason_wire_name(reason))
            );
            // The counts ride in the draft `usage` member when the provider
            // reported both halves it requires, and always in `_meta`, as they
            // do on a version 1 answer.
            if let Some(usage) = usage {
                out.push_str(&spec_usage_member(usage));
                out.push_str(",\"_meta\":{");
                out.push_str(&quoted(USAGE_META));
                out.push(':');
                out.push_str(&usage_value(usage));
                out.push('}');
            }
            out.push('}');
            out
        }
        TurnState::Failed { code, message, data } => {
            let mut out = format!(
                "{{\"sessionUpdate\":\"state_update\",\"state\":\"idle\",\"stopReason\":\"error\",\"error\":{{\"code\":{code},\"message\":{}",
                quoted(message)
            );
            if let Some(data) = data {
                out.push_str(",\"data\":");
                data.render(&mut out);
            }
            out.push_str("}}");
            out
        }
    }
}

/// The `update` member of the `session/update` that marks the end of a
/// replay `session/resume` asked for. It is sent once, after the last
/// replayed update and before the response, even when nothing was replayed.
#[must_use]
pub fn replay_complete() -> String {
    "{\"sessionUpdate\":\"replay_complete\"}".to_owned()
}

/// The result of `session/prompt`: the id the accepted message goes by.
/// How the turn goes is reported by [`state_update`] afterwards.
#[must_use]
pub fn prompt_response(message_id: &str) -> serde_json::Value {
    payloads::prompt_response(message_id)
}

/// The `params` of the `session/request_permission` request that asks about
/// `prompt`.
///
/// The call travels as the `tool_call` subject, a patch on the call already
/// announced, and the request names it in its own `title`. The subject
/// carries no `_meta`: a version 2 client replaces each `_meta` key whole, so
/// a partial `trogonai/toolCall` here would erase what the announcement put
/// there, the delegating call among it.
#[must_use]
pub fn permission_request_params(prompt: &PermissionPrompt<'_>) -> String {
    let mut out = format!(
        concat!(
            "{{\"sessionId\":{},\"title\":{},\"subject\":{{\"type\":\"tool_call\",",
            "\"toolCall\":{{\"toolCallId\":{},\"title\":{},\"kind\":{},\"status\":{},",
            "\"rawInput\":"
        ),
        quoted(prompt.session_id.as_str()),
        quoted(prompt.title),
        quoted(prompt.tool_call_id.as_str()),
        quoted(prompt.title),
        quoted(tool_call_kind_wire_name(prompt.kind)),
        quoted(tool_call_status_wire_name(ToolCallStatus::Pending)),
    );
    out.push_str(prompt.raw_input_json);
    super::v1::write_permission_content(&mut out, prompt.content_text);
    out.push_str("}},\"options\":");
    let options: Vec<serde_json::Value> = PermissionOption::OFFERED
        .iter()
        .map(|option| payloads::permission_option(option.option_id(), option.name(), option.kind()))
        .collect();
    out.push_str(&serde_json::Value::Array(options).to_string());
    out.push('}');
    out
}

/// The result of `session/new` or `session/resume`.
///
/// Version 2 has no modes: the mode is one of the config options. The
/// commands come in the response rather than in an update after it, and an
/// empty list is left out, as the schema writes it.
#[must_use]
pub fn session_setup_response(setup: &SessionSetup<'_>) -> serde_json::Value {
    let mut out = serde_json::Map::new();
    if let Some(session_id) = setup.session_id {
        out.insert("sessionId".to_owned(), serde_json::Value::String(session_id.to_owned()));
    }
    if !setup.config_options.is_empty() {
        out.insert(
            "configOptions".to_owned(),
            setup.config_options.iter().map(config_option).collect(),
        );
    }
    if !setup.commands.is_empty() {
        out.insert("availableCommands".to_owned(), slash_commands(setup.commands));
    }
    serde_json::Value::Object(out)
}

/// The result of `session/set_config_option`.
#[must_use]
pub fn config_options_response(options: &[ConfigOption]) -> serde_json::Value {
    payloads::config_options(options.iter().map(config_option).collect())
}

/// The result of `session/list`.
#[must_use]
pub fn session_list_response(sessions: &[SessionSummary]) -> serde_json::Value {
    payloads::sessions(sessions)
}

/// One configuration option, as a version 2 `SessionConfigOption`.
///
/// Every option is a `select`. Version 2 also has a `boolean` kind, but a
/// client answers one with a different request shape, so on/off options stay
/// selects until the request reader takes that shape.
fn config_option(option: &ConfigOption) -> serde_json::Value {
    // Version 2 has no `other` category; leaving it out is how it says so.
    let category = (option.category != ConfigCategory::Other).then(|| config_category_wire_name(option.category));
    payloads::config_option(option, category, option.choices.iter().map(config_choice).collect())
}

fn config_choice(choice: &ConfigChoice) -> serde_json::Value {
    payloads::config_choice(choice)
}

/// The commands a session offers, as version 2 `AvailableCommand`s: each says
/// it is a command, and its input says it is text.
fn slash_commands(commands: &[SlashCommand]) -> serde_json::Value {
    commands.iter().map(payloads::slash_command).collect()
}

#[cfg(test)]
mod tests;
