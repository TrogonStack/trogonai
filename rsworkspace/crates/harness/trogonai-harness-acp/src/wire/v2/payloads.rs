//! Typed JSON bodies of the version 2 renderers.

use std::collections::BTreeMap;

use serde::Serialize;
use serde_json::Value;

use super::constants::PERMISSION_MODE_META;

/// Serializes a body. Every type here is plain strings and nested values, so it cannot fail.
pub(super) fn to_value<T: Serialize + ?Sized>(value: &T) -> Value {
    serde_json::to_value(value).unwrap_or_default()
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct MessageId<'a> {
    message_id: &'a str,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct PermissionOptionBody {
    option_id: &'static str,
    name: &'static str,
    kind: &'static str,
}

#[derive(Serialize)]
struct Sessions {
    sessions: Vec<SessionBody>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SessionBody {
    session_id: String,
    cwd: String,
    updated_at: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ConfigOptions {
    config_options: Vec<Value>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ConfigOptionBody<'a> {
    config_id: &'a str,
    name: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    description: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    category: Option<&'a str>,
    r#type: &'static str,
    current_value: &'a str,
    options: Vec<Value>,
}

#[derive(Serialize)]
struct ConfigChoiceBody<'a> {
    value: &'a str,
    name: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    description: Option<&'a str>,
    #[serde(rename = "_meta", skip_serializing_if = "Option::is_none")]
    meta: Option<BTreeMap<&'static str, &'a str>>,
}

#[derive(Serialize)]
struct CommandBody {
    r#type: &'static str,
    name: &'static str,
    description: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    input: Option<CommandInput>,
}

#[derive(Serialize)]
struct CommandInput {
    r#type: &'static str,
    hint: &'static str,
}

/// The result of `session/prompt`.
pub(super) fn prompt_response(message_id: &str) -> Value {
    to_value(&MessageId { message_id })
}

/// One offered permission option.
pub(super) fn permission_option(option_id: &'static str, name: &'static str, kind: &'static str) -> Value {
    to_value(&PermissionOptionBody { option_id, name, kind })
}

/// The result of `session/list`.
pub(super) fn sessions(sessions: &[crate::wire::SessionSummary]) -> Value {
    to_value(&Sessions {
        sessions: sessions
            .iter()
            .map(|session| SessionBody {
                session_id: session.session_id.clone(),
                cwd: session.cwd.clone(),
                updated_at: session.updated_at.clone(),
            })
            .collect(),
    })
}

/// The result of `session/set_config_option`.
pub(super) fn config_options(config_options: Vec<Value>) -> Value {
    to_value(&ConfigOptions { config_options })
}

/// One `select` configuration option.
pub(super) fn config_option(option: &crate::wire::ConfigOption, category: Option<&str>, options: Vec<Value>) -> Value {
    to_value(&ConfigOptionBody {
        config_id: option.id,
        name: option.name,
        description: option.description,
        category,
        r#type: "select",
        current_value: &option.current,
        options,
    })
}

/// One choice of a configuration option.
pub(super) fn config_choice(choice: &crate::wire::ConfigChoice) -> Value {
    to_value(&ConfigChoiceBody {
        value: &choice.value,
        name: &choice.name,
        description: choice.description.as_deref(),
        meta: choice
            .permission_mode
            .as_deref()
            .map(|permission_mode| BTreeMap::from([(PERMISSION_MODE_META, permission_mode)])),
    })
}

/// One available command.
pub(super) fn slash_command(command: &crate::wire::SlashCommand) -> Value {
    to_value(&CommandBody {
        r#type: "command",
        name: command.name,
        description: command.description,
        input: command.input_hint.map(|hint| CommandInput { r#type: "text", hint }),
    })
}

#[cfg(test)]
mod tests;
