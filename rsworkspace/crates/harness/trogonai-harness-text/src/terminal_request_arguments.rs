//! Model-facing and internal spellings for nested terminal tool arguments.

use serde_json::{Map, Value};
use trogonai_harness_types::{ArgumentIntegrity, ToolCall};

struct TerminalModelPayloadMapping {
    kind: &'static str,
    model_field: &'static str,
    internal_field: &'static str,
}

mod constants;
use constants::{LEGACY_TERMINAL_ACTIONS, TERMINAL_MODEL_PAYLOAD_MAPPINGS};

fn is_null_placeholder_text(text: &str) -> bool {
    text.trim_matches(|c| matches!(c, ' ' | '\t' | '\r' | '\n'))
        .eq_ignore_ascii_case("null")
}

fn terminal_action_is(object: &Map<String, Value>, action_name: &str) -> bool {
    matches!(
        object.get("action"),
        Some(Value::String(action)) if action == action_name
    )
}

fn terminal_lease_is_absent(value: &Value) -> bool {
    match value {
        Value::Null => true,
        Value::String(text) => is_null_placeholder_text(text),
        _ => false,
    }
}

fn elide_terminal_null_lease(object: &mut Map<String, Value>) {
    let absent = object.get("lease").is_some_and(terminal_lease_is_absent);
    if absent {
        object.remove("lease");
    }
}

fn terminal_payload_mapping(wanted: &str, by_kind: bool) -> Option<&'static TerminalModelPayloadMapping> {
    TERMINAL_MODEL_PAYLOAD_MAPPINGS.iter().find(|mapping| {
        if by_kind {
            mapping.kind == wanted
        } else {
            mapping.model_field == wanted
        }
    })
}

/// reads `input` in place; only removes it once the shape is eligible.
fn normalize_terminal_model_input(object: &mut Map<String, Value>) -> bool {
    if !terminal_action_is(object, "write") {
        return false;
    }
    elide_terminal_null_lease(object);
    if object.contains_key("write") || object.contains_key("lease") {
        return false;
    }
    let Some(Value::Object(input_object)) = object.get("input") else {
        return false;
    };
    if input_object.len() != 1 {
        return false;
    }
    let (input_key, input_value) = input_object
        .iter()
        .next()
        .map(|(key, value)| (key.as_str(), value.clone()))
        .expect("length checked above");
    let Some(mapping) = terminal_payload_mapping(input_key, false) else {
        return false;
    };
    object.remove("input");
    let mut write = Map::new();
    write.insert("kind".to_owned(), Value::String(mapping.kind.to_owned()));
    write.insert(mapping.internal_field.to_owned(), input_value);
    object.insert("write".to_owned(), Value::Object(write));
    true
}

/// Normalizes terminal request arguments when their action is recognized.
#[must_use]
pub fn normalize_terminal_request_arguments(arguments_json: &str) -> Option<String> {
    let mut parsed = serde_json::from_str::<Value>(arguments_json).ok()?;
    let Value::Object(object) = &mut parsed else {
        return None;
    };
    if object.len() != 1 {
        return None;
    }
    let request = object.get_mut("request")?;
    let Value::Object(request_object) = request else {
        return None;
    };
    normalize_terminal_model_input(request_object);
    serde_json::to_string(request).ok()
}

/// Unwraps historical terminal request objects for flat history replay.
///
/// Current flat calls are replayed as stored. Atomic legacy write inputs retain
/// the same compatibility conversion as historical intake.
#[must_use]
pub fn project_terminal_request_arguments(arguments_json: &str) -> Option<String> {
    normalize_terminal_request_arguments(arguments_json)
}

/// Returns `None` when the arguments are not JSON or have no string `action`.
/// Unrecognized actions answer `"unknown"`.
#[must_use]
pub fn legacy_terminal_action(arguments_json: &str) -> Option<&'static str> {
    let parsed = serde_json::from_str::<Value>(arguments_json).ok()?;
    let Value::Object(object) = parsed else {
        return None;
    };
    let Value::String(action) = object.get("action")? else {
        return None;
    };
    for known in LEGACY_TERMINAL_ACTIONS {
        if action == *known {
            return Some(known);
        }
    }
    Some("unknown")
}

/// Maps a legacy `terminal` tool `exec` call into flat `shell` `run` arguments.
#[must_use]
pub fn project_legacy_terminal_exec_arguments(arguments_json: &str) -> Option<String> {
    let parsed = serde_json::from_str::<Value>(arguments_json).ok()?;
    let Value::Object(object) = parsed else {
        return None;
    };
    let Value::String(action) = object.get("action")? else {
        return None;
    };
    if action != "exec" {
        return None;
    }
    let Value::String(command) = object.get("command")? else {
        return None;
    };
    let mut request = Map::new();
    request.insert("action".to_owned(), Value::String("run".to_owned()));
    request.insert("command".to_owned(), Value::String(command.clone()));
    for name in ["cwd", "profile", "timeout_ms"] {
        if let Some(value) = object.get(name) {
            request.insert(name.to_owned(), value.clone());
        }
    }
    serde_json::to_string(&Value::Object(request)).ok()
}

/// Why [`shell_write_lease_session_id`] rejected its input.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InvalidShellWriteLeaseInput;

/// Answers `Ok(None)` when the call is not a `write` action.
pub fn shell_write_lease_session_id(arguments_json: &str) -> Result<Option<String>, InvalidShellWriteLeaseInput> {
    let parsed = serde_json::from_str::<Value>(arguments_json).map_err(|_| InvalidShellWriteLeaseInput)?;
    let Value::Object(object) = parsed else {
        return Err(InvalidShellWriteLeaseInput);
    };
    let Some(Value::String(action)) = object.get("action") else {
        return Err(InvalidShellWriteLeaseInput);
    };
    if action != "write" {
        return Ok(None);
    }
    let Some(Value::String(session_id)) = object.get("session_id") else {
        return Err(InvalidShellWriteLeaseInput);
    };
    if session_id.is_empty() {
        return Err(InvalidShellWriteLeaseInput);
    }
    Ok(Some(session_id.clone()))
}

/// Returns `None` when every call is already canonical or normalization does not apply.
#[must_use]
pub fn normalize_terminal_request_tool_calls(
    attempt_eligible: bool,
    source: &[ToolCall],
    is_terminal_executor: impl Fn(&str) -> bool,
) -> Option<Vec<ToolCall>> {
    if !attempt_eligible {
        return None;
    }

    let mut normalized: Option<Vec<ToolCall>> = None;
    for (index, call) in source.iter().enumerate() {
        if call.argument_integrity() != ArgumentIntegrity::Valid {
            continue;
        }
        if !is_terminal_executor(call.name.as_str()) {
            continue;
        }
        let Some(arguments_json) = normalize_terminal_request_arguments(&call.arguments_json) else {
            continue;
        };
        let owned = normalized.get_or_insert_with(|| source.to_vec());
        owned[index].arguments_json = arguments_json;
    }
    normalized
}

/// Projects arguments for reading a retained tool result.
#[must_use]
pub fn project_read_tool_result_arguments(arguments_json: &str) -> Option<String> {
    let parsed = serde_json::from_str::<Value>(arguments_json).ok()?;
    let Value::Object(object) = parsed else {
        return None;
    };
    if object.len() == 1 && object.contains_key("request") {
        return None;
    }
    let wrapped = Value::Object(Map::from_iter([("request".to_owned(), Value::Object(object))]));
    serde_json::to_string(&wrapped).ok()
}

#[cfg(test)]
mod tests;
