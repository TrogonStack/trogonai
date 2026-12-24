//! Advisory repair for calls the executable decode path refused.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use trogonai_harness_contracts::failure::FieldCorrection;
use trogonai_harness_text::prefix_by_bytes;
use trogonai_harness_tooling::tool_args::is_null_placeholder_text;

use super::arguments::{argument_problem, bounded_yield_time};
use super::fields::{ShellSurface, correction, elide_known_nulls, names_interactive_field};
use super::input::{Action, Input, Key, PUBLIC_FIELD_NAMES, ShellInput};

mod constants;
use constants::{
    MAX_FEEDBACK_BYTES, MAX_OBJECT_FIELDS, RETRY_INSTRUCTION, SESSION_FIELDS_PROBLEM, SESSION_RETRY_INSTRUCTION,
};

#[derive(Serialize)]
struct CorrectionBody<'a> {
    error: CorrectionError<'a>,
}

#[derive(Serialize)]
struct CorrectionError<'a> {
    code: &'static str,
    executed: bool,
    problems: &'a [String],
    #[serde(skip_serializing_if = "Option::is_none")]
    instruction: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    retry_with: Option<&'a Map<String, Value>>,
}

/// [`request_correction`] for a call to the tool offering `surface`.
///
/// A call to `shell` that names a field only `shell_session` takes is pointed at
/// `shell_session` with nothing to retry: dropping `tty`, `chars` or `keys` would run something else.
/// Every other call reads the same under both tools.
#[must_use]
pub fn request_correction_for(surface: ShellSurface, arguments: &Value, supports_tty: bool) -> String {
    if surface == ShellSurface::Shell && names_interactive_field_anywhere(arguments) {
        return correction_json(&[SESSION_FIELDS_PROBLEM.to_owned()], None);
    }
    let instruction = match surface {
        ShellSurface::Shell => RETRY_INSTRUCTION,
        ShellSurface::Session => SESSION_RETRY_INSTRUCTION,
    };
    request_correction_instructed(arguments, supports_tty, instruction)
}

fn names_interactive_field_anywhere(arguments: &Value) -> bool {
    let Some(outer) = arguments.as_object() else {
        return false;
    };
    if names_interactive_field(outer) {
        return true;
    }
    match outer.get("request") {
        Some(Value::Object(request)) => names_interactive_field(request),
        Some(Value::String(text)) => serde_json::from_str::<Value>(text)
            .ok()
            .as_ref()
            .and_then(Value::as_object)
            .is_some_and(names_interactive_field),
        _ => false,
    }
}

/// Builds the document the model reads when a call could not be decoded.
#[must_use]
pub fn request_correction(arguments: &Value, supports_tty: bool) -> String {
    request_correction_instructed(arguments, supports_tty, RETRY_INSTRUCTION)
}

fn request_correction_instructed(arguments: &Value, supports_tty: bool, instruction: &'static str) -> String {
    let serialized = serde_json::to_string(arguments).unwrap_or_default();
    if serialized.len() > MAX_FEEDBACK_BYTES {
        return correction_json(
            &["Arguments are too large to suggest a repair; submit the intended action with only its required fields.".to_owned()],
            None,
        );
    }

    let outer = match arguments {
        Value::Object(object) if object.len() <= MAX_OBJECT_FIELDS => object.clone(),
        Value::Object(_) => {
            return correction_json(&["Shell arguments must be one bounded object.".to_owned()], None);
        }
        _ => {
            return correction_json(&["Shell arguments must be a JSON object.".to_owned()], None);
        }
    };

    let mut problems = Vec::new();
    let mut repairable = true;
    let mut object = outer.clone();

    if let Some(wrapper) = outer.get("request").cloned() {
        problems.push("Put the action fields at the top level; shell takes no request wrapper.".to_owned());
        let mut request = wrapper;
        if let Value::String(text) = &request {
            let Ok(parsed) = serde_json::from_str(text) else {
                return correction_json(&problems, None);
            };
            request = parsed;
        }
        let Value::Object(request_object) = request else {
            return correction_json(&problems, None);
        };
        if request_object.len() > MAX_OBJECT_FIELDS {
            return correction_json(&problems, None);
        }
        object = request_object;
        for (name, value) in &outer {
            if name == "request" {
                continue;
            }
            if object.contains_key(name) {
                repairable = false;
            } else {
                object.insert(name.clone(), value.clone());
            }
        }
    }

    elide_known_nulls(&mut object);

    let action = match object.get("action") {
        Some(Value::String(name)) => match Action::parse(name) {
            Some(action) => action,
            None => {
                problems.push("action must be run, interact, or stop; put the shell command in command.".to_owned());
                return correction_json(&problems, None);
            }
        },
        Some(_) | None => {
            if object.get("action").is_some() {
                problems.push("action must be run, interact, or stop; put the shell command in command.".to_owned());
                return correction_json(&problems, None);
            }
            problems.push("action is required.".to_owned());
            let Some(Value::String(_command)) = object.get("command") else {
                return correction_json(&problems, None);
            };
            if ["session_id", "chars", "keys", "force"]
                .iter()
                .any(|name| object.contains_key(*name))
            {
                return correction_json(&problems, None);
            }
            object.insert("action".to_owned(), Value::String("run".to_owned()));
            Action::Run
        }
    };

    if let Some(field_correction) = correction(action, &object) {
        apply_field_correction(&mut object, action, &field_correction, &mut problems, &mut repairable);
    }

    let (mut canonical, mut canonical_problems, canonical_repairable) = build_canonical(&object, action);
    problems.append(&mut canonical_problems);
    if !canonical_repairable {
        repairable = false;
    }

    if let Ok(mut candidate) = serde_json::from_value::<Input>(Value::Object(canonical.clone())) {
        candidate.yield_time_ms = bounded_yield_time(candidate.action, candidate.yield_time_ms);
        if canonical.contains_key("yield_time_ms") {
            canonical.insert("yield_time_ms".to_owned(), candidate.yield_time_ms.into());
        }
        if let Some(problem) = argument_problem(&candidate) {
            problems.push(problem.to_owned());
            repairable = false;
        }
    } else {
        return correction_json(&problems, None);
    }

    if !supports_tty
        && ["tty", "shell", "chars", "keys"]
            .iter()
            .any(|name| canonical.contains_key(*name))
    {
        problems.push("Interactive Shell fields require a saved session.".to_owned());
        repairable = false;
    }

    if problems.is_empty() {
        problems.push("Submit one Shell action.".to_owned());
    }

    if repairable {
        retry_json(&problems, &canonical, instruction)
    } else {
        correction_json(&problems, None)
    }
}

fn apply_field_correction(
    object: &mut Map<String, Value>,
    action: Action,
    field_correction: &FieldCorrection,
    problems: &mut Vec<String>,
    repairable: &mut bool,
) {
    for name in &field_correction.invalid_fields {
        problems.push(format!(
            "{} is not accepted for {}.",
            prefix_by_bytes(name, 64),
            action.label()
        ));
        if object.get(name).is_some_and(|value| !value.is_null()) {
            *repairable = false;
        }
        object.remove(name);
    }
    for name in &field_correction.missing_fields {
        problems.push(format!("{name} is required for {}.", action.label()));
        *repairable = false;
    }
    for conflict in &field_correction.conflicts {
        problems.push(format!("Choose either {} or {}.", conflict.first(), conflict.second()));
        *repairable = false;
    }
}

fn build_canonical(object: &Map<String, Value>, action: Action) -> (Map<String, Value>, Vec<String>, bool) {
    let mut problems = Vec::new();
    let mut repairable = true;
    let mut canonical = Map::new();

    for name in PUBLIC_FIELD_NAMES {
        let Some(original) = object.get(name) else {
            continue;
        };
        let mut value = original.clone();
        let type_reported = match name {
            "yield_time_ms" | "timeout_ms" => normalize_integer_field(name, &mut value, &mut problems, &mut repairable),
            "tty" | "force" | "clean_start" | "reload" => normalize_bool_field(name, &mut value, &mut problems),
            "action" => normalize_action_field(&mut value, &mut problems),
            "command" | "cwd" | "session_id" | "chars" | "path" => {
                normalize_string_field(name, &mut value, &mut problems)
            }
            "keys" => normalize_keys_field(&mut value, &mut problems),
            "profile" => normalize_profile_field(&mut value, &mut problems),
            "shell" => normalize_shell_field(&mut value, &mut problems, &mut repairable),
            "kind" => false,
            _ => false,
        };

        if let Err(()) = try_parse_field(name, &value, action) {
            if !type_reported {
                problems.push(expected_type_message(name, &value));
            }
            repairable = false;
        }

        canonical.insert(name.to_owned(), value);
    }

    (canonical, problems, repairable)
}

fn normalize_integer_field(name: &str, value: &mut Value, problems: &mut Vec<String>, repairable: &mut bool) -> bool {
    if let Value::String(text) = value {
        problems.push(format!("{name} must be an integer."));
        if let Ok(number) = text.parse::<i64>() {
            *value = json_number(number);
        } else {
            *repairable = false;
        }
        return true;
    }
    false
}

fn normalize_bool_field(name: &str, value: &mut Value, problems: &mut Vec<String>) -> bool {
    if !value.is_boolean() && !value.is_null() {
        problems.push(format!("{name} must be a boolean."));
        return true;
    }
    false
}

fn normalize_action_field(value: &mut Value, problems: &mut Vec<String>) -> bool {
    if value.as_str().and_then(Action::parse).is_none() {
        problems.push("action must be run, interact, or stop; put the shell command in command.".to_owned());
        return true;
    }
    false
}

fn normalize_string_field(name: &str, value: &mut Value, problems: &mut Vec<String>) -> bool {
    if !value.is_string() && !value.is_null() {
        problems.push(format!("{name} must be a string."));
        return true;
    }
    false
}

/// Reads a list written as text, or a key named on its own, as the list it stands for.
fn normalize_keys_field(value: &mut Value, problems: &mut Vec<String>) -> bool {
    if let Value::String(text) = value {
        *value = match serde_json::from_str(text) {
            Ok(list @ Value::Array(_)) => list,
            _ => Value::Array(vec![Value::String(std::mem::take(text))]),
        };
    } else if parse_keys(value) {
        return false;
    }
    let names = Key::ALL.map(Key::label).join(", ");
    problems.push(format!("keys must be a list of {names}; put other text in chars."));
    true
}

fn parse_keys(value: &Value) -> bool {
    Vec::<Key>::deserialize(value).is_ok()
}

fn normalize_profile_field(value: &mut Value, problems: &mut Vec<String>) -> bool {
    if value.is_string() && is_null_placeholder_text(value.as_str().unwrap_or_default()) {
        *value = Value::Null;
    }
    if !value.is_string() && !value.is_null() {
        problems.push("profile must be an advertised value.".to_owned());
        return true;
    }
    false
}

fn normalize_shell_field(value: &mut Value, problems: &mut Vec<String>, repairable: &mut bool) -> bool {
    let Value::Object(shell_object) = value else {
        if !value.is_null() {
            problems.push("shell must be an object matching its schema.".to_owned());
            return true;
        }
        return false;
    };
    let mut shell = Map::new();
    for member in ["kind", "path", "clean_start"] {
        if let Some(supplied) = shell_object.get(member) {
            shell.insert(member.to_owned(), supplied.clone());
        }
    }
    *value = Value::Object(shell);
    if serde_json::from_value::<ShellInput>(value.clone()).is_err() {
        problems.push("shell must be an object matching its schema.".to_owned());
        *repairable = false;
        return true;
    }
    false
}

fn try_parse_field(name: &str, value: &Value, _action: Action) -> Result<(), ()> {
    match name {
        "action" => Action::parse(value.as_str().ok_or(())?).ok_or(()).map(|_| ()),
        "command" | "cwd" | "session_id" | "chars" => {
            if value.is_null() {
                Ok(())
            } else {
                value.as_str().ok_or(()).map(|_| ())
            }
        }
        "yield_time_ms" => value.as_u64().filter(|n| *n <= u32::MAX as u64).map(|_| ()).ok_or(()),
        "timeout_ms" => match value {
            Value::Null => Ok(()),
            Value::Number(number) => number.as_u64().ok_or(()).map(|_| ()),
            _ => Err(()),
        },
        "keys" => parse_keys(value).then_some(()).ok_or(()),
        "tty" | "force" | "reload" => value.as_bool().ok_or(()).map(|_| ()),
        "profile" => {
            if value.is_null() {
                Ok(())
            } else {
                serde_json::from_value::<trogonai_harness_contracts::ShellProfile>(value.clone())
                    .map(|_| ())
                    .map_err(|_| ())
            }
        }
        "shell" => {
            if value.is_null() {
                Ok(())
            } else {
                serde_json::from_value::<ShellInput>(value.clone())
                    .map(|_| ())
                    .map_err(|_| ())
            }
        }
        _ => Ok(()),
    }
}

fn expected_type_message(name: &str, _value: &Value) -> String {
    let expected = match name {
        "yield_time_ms" | "timeout_ms" => "an integer",
        "tty" | "force" | "clean_start" | "reload" => "a boolean",
        "command" | "cwd" | "session_id" | "chars" | "path" => "a string",
        "profile" | "action" | "kind" => "an advertised value",
        _ => "an object matching its schema",
    };
    format!("{name} must be {expected}.")
}

fn json_number(number: i64) -> Value {
    if let Ok(unsigned) = u64::try_from(number) {
        Value::Number(unsigned.into())
    } else {
        Value::Number(number.into())
    }
}

fn correction_json(problems: &[String], candidate: Option<&Map<String, Value>>) -> String {
    match candidate {
        Some(candidate) => retry_json(problems, candidate, RETRY_INSTRUCTION),
        None => body_json(problems, None, None),
    }
}

fn retry_json(problems: &[String], candidate: &Map<String, Value>, instruction: &'static str) -> String {
    body_json(problems, Some(instruction), Some(candidate))
}

#[expect(
    clippy::expect_used,
    reason = "a body of strings, a bool and an already-parsed JSON object always serializes"
)]
fn body_json(problems: &[String], instruction: Option<&'static str>, candidate: Option<&Map<String, Value>>) -> String {
    let body = CorrectionBody {
        error: CorrectionError {
            code: "invalid_shell_request",
            executed: false,
            problems,
            instruction,
            retry_with: candidate,
        },
    };
    serde_json::to_string(&body).expect("a correction body serializes")
}

#[cfg(test)]
mod tests;
