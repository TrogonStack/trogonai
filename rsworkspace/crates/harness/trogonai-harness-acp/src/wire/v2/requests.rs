//! What an ACP protocol version 2 client sends, read into values.
//!
//! Only the requests whose shape version 2 changed have a reader here. The
//! rest, such as a permission answer, are read by
//! [`crate::wire::v1::requests`] for either revision, and [`crate::wire`]
//! says which revision reads what.

use crate::wire::v1::requests::{InvalidParamsError, SetConfigOptionRequest, required_text};

/// Reads the params of a version 2 `session/set_config_option`.
///
/// Version 2 says what kind of value it carries in a required `type`: `id`
/// for a choice from a list, `boolean` for an on/off option, and anything
/// else for kinds added later. Every option this agent advertises is a list
/// of choices, so only `id` names one of its values; the others are answered
/// as invalid params rather than read as some choice.
///
/// # Errors
///
/// [`InvalidParamsError`] when there are no params, they are not an object,
/// `configId` or `type` is absent or not a string, `type` is not `id`, or
/// `value` is absent or not a string.
pub fn parse_set_config_option(
    params: Option<&serde_json::Value>,
) -> Result<SetConfigOptionRequest<'_>, InvalidParamsError> {
    let params = params.ok_or(InvalidParamsError::Missing)?;
    let root = params.as_object().ok_or(InvalidParamsError::NotAnObject)?;
    let config_id = required_text(root, "configId")?;
    if required_text(root, "type")? != "id" {
        return Err(InvalidParamsError::NotAnIdValue);
    }
    Ok(SetConfigOptionRequest {
        config_id,
        value: required_text(root, "value")?,
        params,
    })
}

/// Whether a version 2 `session/resume` asks for the session's history to be
/// replayed.
///
/// An omitted or `null` `replayFrom` asks for none. `{"type": "start"}` asks
/// for all of it, which is the only cursor this agent supports. Anything else
/// is refused rather than read as one of those two.
///
/// # Errors
///
/// [`InvalidParamsError::UnsupportedReplayCursor`] for any other cursor.
pub fn replays_from_start(params: Option<&serde_json::Value>) -> Result<bool, InvalidParamsError> {
    let Some(cursor) = params
        .and_then(|params| params.get("replayFrom"))
        .filter(|cursor| !cursor.is_null())
    else {
        return Ok(false);
    };
    match cursor.get("type").and_then(serde_json::Value::as_str) {
        Some("start") if cursor.is_object() => Ok(true),
        _ => Err(InvalidParamsError::UnsupportedReplayCursor),
    }
}

#[cfg(test)]
mod tests;
