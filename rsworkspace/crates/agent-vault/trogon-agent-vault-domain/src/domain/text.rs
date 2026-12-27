//! Bounded text checks shared by the string value objects.

/// Why a text field was refused.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum TextFieldError {
    #[error("{field} cannot be empty")]
    Empty { field: &'static str },
    #[error("{field} is longer than {max} characters")]
    TooLong { field: &'static str, max: usize },
    #[error("{field} cannot contain control characters")]
    ContainsControlCharacter { field: &'static str },
}

/// Accepts `value` when it is non-empty, at most `max` characters long and free
/// of control characters. The refusal never echoes the value, so a mistyped
/// secret reference cannot reach a log through an error.
pub(crate) fn bounded_text(
    field: &'static str,
    value: impl Into<String>,
    max: usize,
) -> Result<String, TextFieldError> {
    let value = value.into();
    if value.is_empty() {
        return Err(TextFieldError::Empty { field });
    }
    if value.chars().count() > max {
        return Err(TextFieldError::TooLong { field, max });
    }
    if value.chars().any(char::is_control) {
        return Err(TextFieldError::ContainsControlCharacter { field });
    }
    Ok(value)
}
