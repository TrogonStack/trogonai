//! Validating tool argument JSON before it reaches the client.

use serde_json::Value;

/// Why tool arguments could not be validated.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("tool arguments are not valid json")]
pub struct InvalidToolArgumentsJsonError;

/// Former name of [`InvalidToolArgumentsJsonError`].
pub type InvalidToolArgumentsJson = InvalidToolArgumentsJsonError;

/// Parses `arguments_json` and writes canonical JSON to `out`.
///
/// # Errors
///
/// [`InvalidToolArgumentsJsonError`] when the input is not a JSON value.
pub fn write_validated_tool_arguments(arguments_json: &str) -> Result<String, InvalidToolArgumentsJsonError> {
    let parsed: Value = serde_json::from_str(arguments_json).map_err(|_| InvalidToolArgumentsJsonError)?;
    serde_json::to_string(&parsed).map_err(|_| InvalidToolArgumentsJsonError)
}

#[cfg(test)]
mod tests;
