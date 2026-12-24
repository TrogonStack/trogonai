//! The arguments a `bash` call carries, and the schema that describes them.

use std::time::Duration;

use serde_json::{Map, Value};

use super::BashPresentation;
use super::constants::{
    COMMAND_FIELD, DEFAULT_TIMEOUT_S, DESCRIPTION_FIELD, FREEHAND_DESCRIPTION_GUIDANCE, FREEHAND_MAX_TIMEOUT_S,
    FREEHAND_TIMEOUT_DESCRIPTION, MAX_TIMEOUT_S, PI_COMMAND_DESCRIPTION, PI_TIMEOUT_DESCRIPTION,
    SHARED_COMMAND_DESCRIPTION, SHARED_DESCRIPTION_GUIDANCE, SHARED_TIMEOUT_DESCRIPTION, TIMEOUT_FIELD,
    TIMEOUT_S_FIELD,
};

/// A call's arguments, checked.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct BashInput {
    /// The command line handed to bash.
    pub(super) command: String,
    /// How long the command may run, when a deadline applies.
    pub(super) timeout: Option<Duration>,
    /// The timeout as the presentation names it in a result.
    pub(super) timeout_label: Option<String>,
}

/// Reads a call's arguments, or says what is wrong with them.
pub(super) fn decode(presentation: BashPresentation, arguments: &Value) -> Result<BashInput, String> {
    let object = arguments
        .as_object()
        .ok_or_else(|| "bash arguments must be an object".to_owned())?;
    match presentation {
        BashPresentation::Shared => decode_shared(object),
        BashPresentation::FreeHand => decode_freehand(object),
        BashPresentation::Pi => decode_pi(object),
    }
}

fn command(object: &Map<String, Value>) -> Result<String, String> {
    match object.get(COMMAND_FIELD) {
        Some(Value::String(command)) => Ok(command.clone()),
        Some(_) => Err(format!("`{COMMAND_FIELD}` must be a string")),
        None => Err(format!("`{COMMAND_FIELD}` is required")),
    }
}

fn reject_unknown(object: &Map<String, Value>, allowed: &[&str]) -> Result<(), String> {
    if let Some(name) = object.keys().find(|name| !allowed.contains(&name.as_str())) {
        return Err(format!("`{name}` is not a bash argument"));
    }
    Ok(())
}

fn decode_shared(object: &Map<String, Value>) -> Result<BashInput, String> {
    reject_unknown(object, &[COMMAND_FIELD, TIMEOUT_S_FIELD, DESCRIPTION_FIELD])?;
    let command = command(object)?;
    if command.trim().is_empty() {
        return Err(format!("`{COMMAND_FIELD}` must not be empty"));
    }
    let timeout_s = match object.get(TIMEOUT_S_FIELD) {
        None | Some(Value::Null) => DEFAULT_TIMEOUT_S,
        Some(value) => match value.as_u64() {
            Some(seconds) if (1..=MAX_TIMEOUT_S).contains(&seconds) => seconds,
            _ => {
                return Err(format!(
                    "`{TIMEOUT_S_FIELD}` must be a whole number of seconds from 1 to {MAX_TIMEOUT_S}"
                ));
            }
        },
    };
    match object.get(DESCRIPTION_FIELD) {
        None | Some(Value::Null | Value::String(_)) => {}
        Some(_) => return Err(format!("`{DESCRIPTION_FIELD}` must be a string")),
    }
    Ok(BashInput {
        command,
        timeout: Some(Duration::from_secs(timeout_s)),
        timeout_label: Some(timeout_s.to_string()),
    })
}

fn decode_freehand(object: &Map<String, Value>) -> Result<BashInput, String> {
    // The advertised schema requires description. The headless runtime
    // checks only the command and timeout before command admission.
    let command = command(object)?;
    let timeout_s = match object.get(TIMEOUT_S_FIELD) {
        None | Some(Value::Null) => DEFAULT_TIMEOUT_S,
        Some(value) => freehand_timeout(value)?,
    };
    Ok(BashInput {
        command,
        timeout: Some(Duration::from_secs(timeout_s)),
        timeout_label: Some(timeout_s.to_string()),
    })
}

fn freehand_timeout(value: &Value) -> Result<u64, String> {
    let seconds = match value {
        Value::Number(number) => number.as_f64(),
        Value::String(text) if text.trim().bytes().all(|b| b.is_ascii_digit()) => text.trim().parse().ok(),
        _ => None,
    }
    .filter(|seconds| seconds.is_finite())
    .ok_or_else(|| format!("bash: {TIMEOUT_S_FIELD} must be a number of seconds; nothing was run"))?;
    let seconds = seconds.trunc() as i128;
    if !(1..=i128::from(FREEHAND_MAX_TIMEOUT_S)).contains(&seconds) {
        return Err(format!(
            "bash: {TIMEOUT_S_FIELD} must be between 1 and {FREEHAND_MAX_TIMEOUT_S} seconds, got {seconds}; the command was not run"
        ));
    }
    Ok(seconds as u64)
}

fn decode_pi(object: &Map<String, Value>) -> Result<BashInput, String> {
    let command = command(object)?;
    let (timeout, timeout_label) = match object.get(TIMEOUT_FIELD) {
        None => (None, None),
        Some(value) => {
            let (timeout, seconds) = pi_timeout(value)?;
            (Some(timeout), Some(pi_timeout_label(seconds)))
        }
    };
    Ok(BashInput {
        command,
        timeout,
        timeout_label,
    })
}

fn pi_timeout(value: &Value) -> Result<(Duration, f64), String> {
    let seconds = value
        .as_f64()
        .ok_or_else(|| format!("`{TIMEOUT_FIELD}` must be a finite number of seconds"))?;
    if !seconds.is_finite() || seconds <= 0.0 {
        return Err(format!("`{TIMEOUT_FIELD}` must be a finite number of seconds"));
    }
    if seconds * 1000.0 > f64::from(i32::MAX) {
        return Err(format!("`{TIMEOUT_FIELD}` exceeds the maximum of 2147483.647 seconds"));
    }
    let timeout = Duration::try_from_secs_f64(seconds)
        .map_err(|_| format!("`{TIMEOUT_FIELD}` must be a finite number of seconds"))?;
    Ok((timeout, seconds))
}

fn pi_timeout_label(seconds: f64) -> String {
    if seconds.fract() == 0.0 {
        format!("{}", seconds as u64)
    } else {
        seconds.to_string()
    }
}

/// The JSON schema the model fills in.
pub(super) fn input_schema(presentation: BashPresentation) -> Value {
    match presentation {
        BashPresentation::Shared => shared_schema(),
        BashPresentation::FreeHand => freehand_schema(),
        BashPresentation::Pi => pi_schema(),
    }
}

fn shared_schema() -> Value {
    let mut command = Map::new();
    command.insert("type".to_owned(), Value::from("string"));
    command.insert("description".to_owned(), Value::from(SHARED_COMMAND_DESCRIPTION));

    let mut timeout = Map::new();
    timeout.insert("type".to_owned(), Value::from("integer"));
    timeout.insert("minimum".to_owned(), Value::from(1));
    timeout.insert("maximum".to_owned(), Value::from(MAX_TIMEOUT_S));
    timeout.insert("default".to_owned(), Value::from(DEFAULT_TIMEOUT_S));
    timeout.insert("description".to_owned(), Value::from(SHARED_TIMEOUT_DESCRIPTION));

    let mut description = Map::new();
    description.insert("type".to_owned(), Value::from("string"));
    description.insert("description".to_owned(), Value::from(SHARED_DESCRIPTION_GUIDANCE));

    let mut properties = Map::new();
    properties.insert(COMMAND_FIELD.to_owned(), Value::Object(command));
    properties.insert(TIMEOUT_S_FIELD.to_owned(), Value::Object(timeout));
    properties.insert(DESCRIPTION_FIELD.to_owned(), Value::Object(description));

    closed_object(properties, &[COMMAND_FIELD])
}

fn freehand_schema() -> Value {
    let mut command = Map::new();
    command.insert("type".to_owned(), Value::from("string"));

    let mut timeout = Map::new();
    timeout.insert("type".to_owned(), Value::from("integer"));
    timeout.insert("description".to_owned(), Value::from(FREEHAND_TIMEOUT_DESCRIPTION));

    let mut description = Map::new();
    description.insert("type".to_owned(), Value::from("string"));
    description.insert("description".to_owned(), Value::from(FREEHAND_DESCRIPTION_GUIDANCE));

    let mut properties = Map::new();
    properties.insert(COMMAND_FIELD.to_owned(), Value::Object(command));
    properties.insert(TIMEOUT_S_FIELD.to_owned(), Value::Object(timeout));
    properties.insert(DESCRIPTION_FIELD.to_owned(), Value::Object(description));

    closed_object(properties, &[COMMAND_FIELD, DESCRIPTION_FIELD])
}

fn pi_schema() -> Value {
    let mut command = Map::new();
    command.insert("type".to_owned(), Value::from("string"));
    command.insert("description".to_owned(), Value::from(PI_COMMAND_DESCRIPTION));

    let mut timeout = Map::new();
    timeout.insert("type".to_owned(), Value::from("number"));
    timeout.insert("description".to_owned(), Value::from(PI_TIMEOUT_DESCRIPTION));

    let mut properties = Map::new();
    properties.insert(COMMAND_FIELD.to_owned(), Value::Object(command));
    properties.insert(TIMEOUT_FIELD.to_owned(), Value::Object(timeout));

    let mut schema = Map::new();
    schema.insert("type".to_owned(), Value::from("object"));
    schema.insert("properties".to_owned(), Value::Object(properties));
    schema.insert("required".to_owned(), Value::Array(vec![Value::from(COMMAND_FIELD)]));
    Value::Object(schema)
}

fn closed_object(properties: Map<String, Value>, required: &[&str]) -> Value {
    let mut schema = Map::new();
    schema.insert("type".to_owned(), Value::from("object"));
    schema.insert("properties".to_owned(), Value::Object(properties));
    schema.insert(
        "required".to_owned(),
        Value::Array(required.iter().copied().map(Value::from).collect()),
    );
    schema.insert("additionalProperties".to_owned(), Value::Bool(false));
    Value::Object(schema)
}
