//! Reading one `shell` call's arguments.

use serde_json::{Map, Value};
use trogonai_harness_tooling::tool_args::ToolArguments;

use super::arguments::{argument_problem, bounded_yield_time};
use super::fields::{ShellSurface, correction, elide_known_nulls, infer_action, names_interactive_field};
use super::input::{Action, Input};

mod constants;
use constants::COMPOSITE_FIELDS;

/// Why a shell request could not be decoded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DecodeError;

/// Reads the arguments of one `shell` call.
///
/// # Errors
///
/// Returns an error when the arguments are not an object, name no action and
/// fit none or several, carry fields that action does not use, or break one of the value
/// rules checked before execution.
pub fn try_decode(arguments: &Value) -> Result<Input, DecodeError> {
    let mut object = arguments.as_object().ok_or(DecodeError)?.clone();
    let action = match object.get("action") {
        Some(named) => named.as_str().and_then(Action::parse).ok_or(DecodeError)?,
        None => infer_action(&object).ok_or(DecodeError)?,
    };
    elide_known_nulls(&mut object);
    object.insert("action".to_owned(), Value::String(action.label().to_owned()));
    if correction(action, &object).is_some() {
        return Err(DecodeError);
    }
    normalize_composites(&mut object)?;
    let had_yield_time = object.contains_key("yield_time_ms");
    let mut input: Input = serde_json::from_value(Value::Object(object)).map_err(|_| DecodeError)?;
    if !had_yield_time {
        input.yield_time_ms = Input::default_yield_time(action);
    }
    input.yield_time_ms = bounded_yield_time(action, input.yield_time_ms);
    if argument_problem(&input).is_some() {
        return Err(DecodeError);
    }
    Ok(input)
}

/// Reads the arguments of one call to the tool offering `surface`.
///
/// `shell_session` takes everything [`try_decode`] does. `shell` also refuses a call that names
/// one of the fields only `shell_session` takes.
///
/// # Errors
///
/// As [`try_decode`], and for `shell` a call naming an interactive field.
pub fn try_decode_for(surface: ShellSurface, arguments: &Value) -> Result<Input, DecodeError> {
    let input = try_decode(arguments)?;
    if surface == ShellSurface::Shell && arguments.as_object().is_some_and(names_interactive_field) {
        return Err(DecodeError);
    }
    Ok(input)
}

/// Reads one call, or returns the correction document the model should see.
pub fn decode(arguments: &Value, supports_tty: bool) -> Result<Input, String> {
    match try_decode(arguments) {
        Ok(input) => Ok(input),
        Err(DecodeError) => Err(super::correction::request_correction(arguments, supports_tty)),
    }
}

/// [`decode`] for the tool offering `surface`.
pub fn decode_for(surface: ShellSurface, arguments: &Value, supports_tty: bool) -> Result<Input, String> {
    match try_decode_for(surface, arguments) {
        Ok(input) => Ok(input),
        Err(DecodeError) => Err(super::correction::request_correction_for(
            surface,
            arguments,
            supports_tty,
        )),
    }
}

fn normalize_composites(object: &mut Map<String, Value>) -> Result<(), DecodeError> {
    let args = ToolArguments::from(object.clone());
    for name in COMPOSITE_FIELDS {
        let Some(value) = object.get_mut(name) else {
            continue;
        };
        args.normalize_composite_object_value(value).map_err(|_| DecodeError)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests;
