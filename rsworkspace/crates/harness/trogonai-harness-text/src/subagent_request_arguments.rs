//! Canonical spelling for nested subagent tool arguments.

use serde_json::{Map, Value};
use trogonai_harness_types::{ArgumentIntegrity, ToolCall};

const LEGACY_SUBAGENT_COMMANDS: &[&str] = &["create", "inspect", "message", "relationship", "configure", "lifecycle"];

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

/// Returns `None` when the arguments are not JSON or have no `command` object.
/// A malformed command wrapper answers `"unknown"`.
#[must_use]
pub fn legacy_subagent_action(arguments_json: &str) -> Option<&'static str> {
    let parsed = serde_json::from_str::<Value>(arguments_json).ok()?;
    let Value::Object(object) = parsed else {
        return None;
    };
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
mod tests {
    use super::*;
    use trogonai_harness_types::{ToolCallId, ToolName};

    #[test]
    fn flat_run_arguments_gain_a_request_wrapper() {
        assert_eq!(
            normalize_subagent_request_arguments(r#"{"action":"run","task":"review"}"#),
            Some(r#"{"request":{"action":"run","task":"review"}}"#.to_owned())
        );
    }

    #[test]
    fn canonical_nested_arguments_are_left_alone() {
        assert!(normalize_subagent_request_arguments(r#"{"request":{"action":"run","task":"canonical"}}"#).is_none());
    }

    #[test]
    fn legacy_command_shapes_are_not_normalized() {
        assert!(
            normalize_subagent_request_arguments(r#"{"command":{"lifecycle":{"id":"child-4","action":"cancel"}}}"#)
                .is_none()
        );
    }

    #[test]
    fn legacy_subagent_command_branches_are_named() {
        assert_eq!(
            legacy_subagent_action(r#"{"command":{"lifecycle":{"id":"child-4"}}}"#),
            Some("lifecycle")
        );
        assert_eq!(
            legacy_subagent_action(r#"{"command":{"run":{},"extra":{}}}"#),
            Some("unknown")
        );
        assert!(legacy_subagent_action(r#"{"action":"run"}"#).is_none());
    }

    #[test]
    fn subagent_result_content_compacts_extra_fields() {
        assert_eq!(
            project_subagent_result_content(r#"{"ok":true,"result":"done","error_code":null,"trace_id":"x"}"#),
            Some(r#"{"ok":true,"result":"done","error_code":null}"#.to_owned())
        );
        assert!(project_subagent_result_content(r#"{"ok":true,"result":"done","error_code":null}"#).is_none());
    }

    fn subagent_call(id: &str, arguments_json: &str) -> ToolCall {
        ToolCall::local(
            ToolCallId::new(id).expect("id"),
            ToolName::new("subagent").expect("name"),
            arguments_json.to_owned(),
        )
    }

    fn is_subagent(name: &str) -> bool {
        name == "subagent"
    }

    #[test]
    fn subagent_request_normalization_follows_effective_attempt_advertisement() {
        let calls = [
            subagent_call("flat", r#"{"action":"run","task":"review"}"#),
            subagent_call(
                "message",
                r#"{"request":{"action":"message","agent":"reviewer","message":"review"}}"#,
            ),
            subagent_call("canonical", r#"{"request":{"action":"run","task":"canonical"}}"#),
            subagent_call(
                "legacy",
                r#"{"command":{"lifecycle":{"id":"child-4","action":"cancel"}}}"#,
            ),
        ];
        let normalized = normalize_subagent_request_tool_calls(true, &calls, is_subagent).expect("changed");
        assert_eq!(
            normalized[0].arguments_json,
            r#"{"request":{"action":"run","task":"review"}}"#
        );
        assert_eq!(normalized[1].arguments_json, calls[1].arguments_json);
        assert_eq!(normalized[2].arguments_json, calls[2].arguments_json);
        assert_eq!(normalized[3].arguments_json, calls[3].arguments_json);
        assert!(normalize_subagent_request_tool_calls(false, &calls, is_subagent).is_none());
    }
}
