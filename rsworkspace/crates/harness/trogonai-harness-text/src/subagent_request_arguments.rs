//! Canonical spelling for nested subagent tool arguments.

use serde_json::{Map, Value};
use trogonai_harness_types::{ArgumentIntegrity, ToolCall};

mod constants;
use constants::LEGACY_SUBAGENT_COMMANDS;

fn managed_subagent_action(action: &str) -> Option<&'static str> {
    match action {
        "run" => Some("run"),
        "message" => Some("message"),
        _ => None,
    }
}

/// Returns `None` when the arguments are not eligible for normalization or are
/// already canonical.
#[must_use]
pub fn normalize_subagent_request_arguments(arguments_json: &str) -> Option<String> {
    let mut parsed = serde_json::from_str::<Value>(arguments_json).ok()?;
    let Value::Object(object) = &mut parsed else {
        return None;
    };

    // A model that mixes the two forms sends the simple one inside the full
    // one. With nothing else in either wrapper it can only mean the request,
    // and refusing it got the same call resent, not fixed.
    if let Some(request) = request_inside_command(object) {
        let unwrapped = Value::Object(Map::from_iter([("request".to_owned(), request)]));
        let unwrapped = serde_json::to_string(&unwrapped).ok()?;
        return normalize_subagent_request_arguments(&unwrapped).or(Some(unwrapped));
    }

    if object.contains_key("request") {
        if object.len() != 1 {
            return None;
        }
        let request = object.get_mut("request")?;
        let Value::Object(request_object) = request else {
            return None;
        };
        let action = request_object.get_mut("action")?;
        let Value::String(action_name) = action else {
            return None;
        };
        let canonical = managed_subagent_action(action_name)?;
        if *action_name == canonical {
            return None;
        }
        *action = Value::String(canonical.to_owned());
        return serde_json::to_string(&parsed).ok();
    }

    let action = object.get_mut("action")?;
    let Value::String(action_name) = action else {
        return None;
    };
    let canonical = managed_subagent_action(action_name)?;
    action.clone_from(&Value::String(canonical.to_owned()));
    let wrapped = Value::Object(Map::from_iter([("request".to_owned(), parsed)]));
    serde_json::to_string(&wrapped).ok()
}

/// The `request` of `{"command": {"request": ...}}` when nothing else sits in
/// either object.
fn request_inside_command(object: &Map<String, Value>) -> Option<Value> {
    let Some(Value::Object(command)) = object.get("command") else {
        return None;
    };
    (object.len() == 1 && command.len() == 1)
        .then(|| command.get("request").cloned())
        .flatten()
}

/// Returns `None` when the arguments are not JSON or have no `command` object.
/// A malformed command wrapper answers `"unknown"`.
#[must_use]
pub fn legacy_subagent_action(arguments_json: &str) -> Option<&'static str> {
    let parsed = serde_json::from_str::<Value>(arguments_json).ok()?;
    let Value::Object(object) = parsed else {
        return None;
    };
    // A request sent inside `command` is a request, not a removed command:
    // the normalizer unwraps it, so history must keep it rather than drop it.
    if request_inside_command(&object).is_some() {
        return None;
    }
    let command = object.get("command")?;
    let Value::Object(command_object) = command else {
        return Some("unknown");
    };
    if command_object.len() != 1 {
        return Some("unknown");
    }
    let branch = command_object.keys().next()?;
    for known in LEGACY_SUBAGENT_COMMANDS {
        if branch == *known {
            return Some(known);
        }
    }
    Some("unknown")
}

/// Returns `None` when every call is already canonical or normalization does not apply.
#[must_use]
pub fn normalize_subagent_request_tool_calls(
    attempt_eligible: bool,
    source: &[ToolCall],
    is_subagent_executor: impl Fn(&str) -> bool,
) -> Option<Vec<ToolCall>> {
    if !attempt_eligible {
        return None;
    }

    let mut normalized: Option<Vec<ToolCall>> = None;
    for (index, call) in source.iter().enumerate() {
        if call.argument_integrity() != ArgumentIntegrity::Valid {
            continue;
        }
        if !is_subagent_executor(call.name.as_str()) {
            continue;
        }
        let Some(arguments_json) = normalize_subagent_request_arguments(&call.arguments_json) else {
            continue;
        };
        let owned = normalized.get_or_insert_with(|| source.to_vec());
        owned[index].arguments_json = arguments_json;
    }
    normalized
}

/// Returns `None` when the content is already the compact ok/result/error_code
/// shape or is not eligible for compaction.
#[must_use]
pub fn project_subagent_result_content(content: &str) -> Option<String> {
    let parsed = serde_json::from_str::<Value>(content).ok()?;
    let Value::Object(object) = parsed else {
        return None;
    };
    if object.len() == 3
        && object.contains_key("ok")
        && object.contains_key("result")
        && object.contains_key("error_code")
    {
        return None;
    }
    let ok = object.get("ok")?;
    let error_code = object.get("error_code")?;
    let result = object.get("result").cloned().unwrap_or(Value::Null);
    if !ok.is_boolean() {
        return None;
    }
    if !matches!(error_code, Value::Null | Value::String(_)) {
        return None;
    }
    if !matches!(result, Value::Null | Value::String(_)) {
        return None;
    }
    let compact = Value::Object(Map::from_iter([
        ("ok".to_owned(), ok.clone()),
        ("result".to_owned(), result),
        ("error_code".to_owned(), error_code.clone()),
    ]));
    serde_json::to_string(&compact).ok()
}

#[cfg(test)]
mod tests;
