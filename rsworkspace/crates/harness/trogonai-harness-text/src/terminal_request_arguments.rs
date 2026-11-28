//! Model-facing and internal spellings for nested terminal tool arguments.

use serde_json::{Map, Value};
use trogonai_harness_types::{ArgumentIntegrity, ToolCall};

struct TerminalModelPayloadMapping {
    kind: &'static str,
    model_field: &'static str,
    internal_field: &'static str,
}

const TERMINAL_MODEL_PAYLOAD_MAPPINGS: [TerminalModelPayloadMapping; 4] = [
    TerminalModelPayloadMapping {
        kind: "text",
        model_field: "text",
        internal_field: "text",
    },
    TerminalModelPayloadMapping {
        kind: "keys",
        model_field: "keys",
        internal_field: "keys",
    },
    TerminalModelPayloadMapping {
        kind: "controls",
        model_field: "controls",
        internal_field: "controls",
    },
    TerminalModelPayloadMapping {
        kind: "paste",
        model_field: "paste",
        internal_field: "text",
    },
];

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

const LEGACY_TERMINAL_ACTIONS: &[&str] = &[
    "exec", "start", "read", "screen", "write", "wait", "monitor", "inspect", "list", "resize", "signal", "close",
];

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
mod tests {
    use super::*;
    use trogonai_harness_types::{ToolCallId, ToolName};

    #[test]
    fn historical_model_inputs_still_normalize_every_atomic_write_payload() {
        let cases = [
            (
                r#"{"action":"write","session_id":"terminal-a","write":{"kind":"text","text":"hello"}}"#,
                r#"{"request":{"action":"write","session_id":"terminal-a","input":{"text":"hello"}}}"#,
            ),
            (
                r#"{"action":"write","session_id":"terminal-a","write":{"kind":"keys","keys":["enter"]}}"#,
                r#"{"request":{"action":"write","session_id":"terminal-a","input":{"keys":["enter"]}}}"#,
            ),
            (
                r#"{"action":"write","session_id":"terminal-a","write":{"kind":"controls","controls":[108]}}"#,
                r#"{"request":{"action":"write","session_id":"terminal-a","input":{"controls":[108]}}}"#,
            ),
            (
                r#"{"action":"write","session_id":"terminal-a","write":{"kind":"paste","text":"large"}}"#,
                r#"{"request":{"action":"write","session_id":"terminal-a","input":{"paste":"large"}}}"#,
            ),
        ];
        for (internal, model) in cases {
            assert!(project_terminal_request_arguments(internal).is_none());
            let normalized = project_terminal_request_arguments(model).unwrap_or_else(|| panic!("normalize {model}"));
            assert_eq!(normalized, internal);
        }
    }

    #[test]
    fn historical_null_leases_are_elided_during_projection() {
        let input =
            r#"{"request":{"action":"write","session_id":"terminal-a","lease":null,"input":{"keys":["enter"]}}}"#;
        let projected = project_terminal_request_arguments(input).expect("project");
        assert_eq!(
            projected,
            r#"{"action":"write","session_id":"terminal-a","write":{"kind":"keys","keys":["enter"]}}"#
        );
    }

    #[test]
    fn historical_textual_null_leases_are_elided_during_projection() {
        let input =
            r#"{"request":{"action":"write","session_id":"terminal-a","lease":"null","input":{"keys":["enter"]}}}"#;
        let projected = project_terminal_request_arguments(input).expect("project");
        assert!(!projected.contains("lease"));
    }

    #[test]
    fn historical_explicit_leases_survive_projection() {
        let input =
            r#"{"request":{"action":"write","session_id":"terminal-a","lease":"use","input":{"keys":["enter"]}}}"#;
        let projected = project_terminal_request_arguments(input).expect("project");
        assert!(projected.contains(r#""lease":"use""#));
    }

    #[test]
    fn read_tool_result_projection_wraps_flat_objects() {
        assert_eq!(
            project_read_tool_result_arguments(r#"{"action":"list"}"#),
            Some(r#"{"request":{"action":"list"}}"#.to_owned())
        );
        assert!(project_read_tool_result_arguments(r#"{"request":{"action":"list"}}"#).is_none());
    }

    #[test]
    fn legacy_terminal_actions_are_recognized_and_unknown_ones_are_named() {
        assert_eq!(
            legacy_terminal_action(r#"{"action":"exec","command":"ls"}"#),
            Some("exec")
        );
        assert_eq!(legacy_terminal_action(r#"{"action":"nope"}"#), Some("unknown"));
        assert!(legacy_terminal_action("not json").is_none());
    }

    #[test]
    fn legacy_exec_arguments_project_to_shell_run() {
        assert_eq!(
            project_legacy_terminal_exec_arguments(r#"{"action":"exec","command":":","cwd":"/tmp","timeout_ms":1000}"#),
            Some(r#"{"action":"run","command":":","cwd":"/tmp","timeout_ms":1000}"#.to_owned())
        );
        assert!(project_legacy_terminal_exec_arguments(r#"{"action":"write"}"#).is_none());
    }

    #[test]
    fn shell_write_lease_session_id_is_read_from_write_calls() {
        assert_eq!(
            shell_write_lease_session_id(
                r#"{"action":"write","session_id":"shell-one","input":{"kind":"text","text":"input"}}"#
            ),
            Ok(Some("shell-one".to_owned()))
        );
        assert_eq!(shell_write_lease_session_id(r#"{"action":"list"}"#), Ok(None));
    }

    #[test]
    fn shell_write_lease_session_id_rejects_malformed_write_arguments() {
        assert_eq!(
            shell_write_lease_session_id(r#"{"action":"write"}"#),
            Err(InvalidShellWriteLeaseInput)
        );
        assert_eq!(
            shell_write_lease_session_id(r#"{"action":"write","session_id":""}"#),
            Err(InvalidShellWriteLeaseInput)
        );
        assert_eq!(
            shell_write_lease_session_id("not json"),
            Err(InvalidShellWriteLeaseInput)
        );
    }

    fn terminal_call(id: &str, arguments_json: &str) -> ToolCall {
        ToolCall::local(
            ToolCallId::new(id).expect("id"),
            ToolName::new("terminal").expect("name"),
            arguments_json.to_owned(),
        )
    }

    fn is_native_terminal(name: &str) -> bool {
        name == "terminal"
    }

    #[test]
    fn terminal_request_normalization_unwraps_only_exact_eligible_native_calls() {
        let wrapped = r#"{"request":{"action":"exec","command":"printf ok"}}"#;
        let calls = [
            ToolCall::provider_executed(
                ToolCallId::new("terminal-call").expect("id"),
                ToolName::new("terminal").expect("name"),
                wrapped.to_owned(),
                "provider-result".to_owned(),
            )
            .announced_as(ToolCallId::new("provisional-terminal").expect("id")),
            ToolCall::local(
                ToolCallId::new("other-call").expect("id"),
                ToolName::new("read_file").expect("name"),
                r#"{"path":"README.md"}"#.to_owned(),
            ),
        ];
        let normalized = normalize_terminal_request_tool_calls(true, &calls, is_native_terminal).expect("changed");
        assert_eq!(
            normalized[0].arguments_json,
            r#"{"action":"exec","command":"printf ok"}"#
        );
        assert_eq!(normalized[0].id, calls[0].id);
        assert_eq!(normalized[0].provisional_id, calls[0].provisional_id);
        assert_eq!(normalized[0].provenance, calls[0].provenance);
        assert_eq!(normalized[1].arguments_json, calls[1].arguments_json);

        let inferred_write = [terminal_call(
            "inferred-write",
            r#"{"request":{"action":"write","session_id":"terminal-a","input":{"keys":["enter"]}}}"#,
        )];
        let normalized =
            normalize_terminal_request_tool_calls(true, &inferred_write, is_native_terminal).expect("changed");
        assert_eq!(
            normalized[0].arguments_json,
            r#"{"action":"write","session_id":"terminal-a","write":{"kind":"keys","keys":["enter"]}}"#
        );

        let semantic_null_writes = [
            terminal_call(
                "null-lease-write",
                r#"{"request":{"action":"write","session_id":"terminal-a","lease":null,"input":{"keys":["enter"]}}}"#,
            ),
            terminal_call(
                "textual-null-lease-write",
                r#"{"request":{"action":"write","session_id":"terminal-a","lease":"null","input":{"keys":["enter"]}}}"#,
            ),
        ];
        let normalized =
            normalize_terminal_request_tool_calls(true, &semantic_null_writes, is_native_terminal).expect("changed");
        for call in &normalized {
            assert_eq!(
                call.arguments_json,
                r#"{"action":"write","session_id":"terminal-a","write":{"kind":"keys","keys":["enter"]}}"#
            );
        }

        let invalid_input = [terminal_call(
            "invalid-input",
            r#"{"request":{"action":"write","session_id":"terminal-a","input":{"text":"x","keys":["enter"]}}}"#,
        )];
        let normalized =
            normalize_terminal_request_tool_calls(true, &invalid_input, is_native_terminal).expect("changed");
        assert_eq!(
            normalized[0].arguments_json,
            r#"{"action":"write","session_id":"terminal-a","input":{"text":"x","keys":["enter"]}}"#
        );

        assert!(normalize_terminal_request_tool_calls(false, &calls, is_native_terminal).is_none());
        assert!(normalize_terminal_request_tool_calls(true, &calls, |_| false).is_none());

        let non_exact = [terminal_call(
            "non-exact",
            r#"{"request":{"action":"exec","command":"true"},"extra":true}"#,
        )];
        assert!(normalize_terminal_request_tool_calls(true, &non_exact, is_native_terminal).is_none());

        let malformed = [ToolCall::local(
            ToolCallId::new("malformed").expect("id"),
            ToolName::new("terminal").expect("name"),
            "{".to_owned(),
        )];
        assert!(normalize_terminal_request_tool_calls(true, &malformed, is_native_terminal).is_none());
    }
}
