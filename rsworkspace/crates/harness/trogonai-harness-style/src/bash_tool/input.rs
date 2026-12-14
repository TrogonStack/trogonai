//! The arguments a `bash` call carries, and the schema that describes them.

use std::time::Duration;

use serde_json::{Map, Value};

use super::constants::{COMMAND_FIELD, DEFAULT_TIMEOUT_S, DESCRIPTION_FIELD, MAX_TIMEOUT_S, TIMEOUT_FIELD};

/// A call's arguments, checked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct BashInput {
    /// The command line handed to bash.
    pub(super) command: String,
    /// How long the command may run.
    pub(super) timeout: Duration,
    /// The seconds `timeout` was given in.
    pub(super) timeout_s: u64,
}

/// Reads a call's arguments, or says what is wrong with them.
pub(super) fn decode(arguments: &Value) -> Result<BashInput, String> {
    let object = arguments
        .as_object()
        .ok_or_else(|| "bash arguments must be an object".to_owned())?;
    let command = match object.get(COMMAND_FIELD) {
        Some(Value::String(command)) if !command.trim().is_empty() => command.clone(),
        Some(Value::String(_)) => return Err(format!("`{COMMAND_FIELD}` must not be empty")),
        Some(_) => return Err(format!("`{COMMAND_FIELD}` must be a string")),
        None => return Err(format!("`{COMMAND_FIELD}` is required")),
    };
    let timeout_s = match object.get(TIMEOUT_FIELD) {
        None | Some(Value::Null) => DEFAULT_TIMEOUT_S,
        Some(value) => match value.as_u64() {
            Some(seconds) if (1..=MAX_TIMEOUT_S).contains(&seconds) => seconds,
            _ => {
                return Err(format!(
                    "`{TIMEOUT_FIELD}` must be a whole number of seconds from 1 to {MAX_TIMEOUT_S}"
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
        timeout: Duration::from_secs(timeout_s),
        timeout_s,
    })
}

/// The JSON schema the model fills in.
pub(super) fn input_schema() -> Value {
    let mut command = Map::new();
    command.insert("type".to_owned(), Value::from("string"));
    command.insert("description".to_owned(), Value::from("The command line to run."));

    let mut timeout = Map::new();
    timeout.insert("type".to_owned(), Value::from("integer"));
    timeout.insert("minimum".to_owned(), Value::from(1));
    timeout.insert("maximum".to_owned(), Value::from(MAX_TIMEOUT_S));
    timeout.insert("default".to_owned(), Value::from(DEFAULT_TIMEOUT_S));
    timeout.insert(
        "description".to_owned(),
        Value::from("Seconds before the command and everything it started are killed."),
    );

    let mut description = Map::new();
    description.insert("type".to_owned(), Value::from("string"));
    description.insert(
        "description".to_owned(),
        Value::from("A few words on what the command is for."),
    );

    let mut properties = Map::new();
    properties.insert(COMMAND_FIELD.to_owned(), Value::Object(command));
    properties.insert(TIMEOUT_FIELD.to_owned(), Value::Object(timeout));
    properties.insert(DESCRIPTION_FIELD.to_owned(), Value::Object(description));

    let mut schema = Map::new();
    schema.insert("type".to_owned(), Value::from("object"));
    schema.insert("properties".to_owned(), Value::Object(properties));
    schema.insert("required".to_owned(), Value::Array(vec![Value::from(COMMAND_FIELD)]));
    schema.insert("additionalProperties".to_owned(), Value::Bool(false));
    Value::Object(schema)
}
