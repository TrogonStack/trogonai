//! Tool-result failures the shell execution slice reports.

/// A structured refusal when the shell runtime is not wired.
#[must_use]
pub fn unavailable() -> String {
    r#"{"error":{"tool":"shell","code":"unavailable","retryable":false}}"#.to_owned()
}

/// A structured refusal when the runtime raised an error.
#[must_use]
pub fn runtime_failure(error: &dyn std::error::Error) -> String {
    format!(
        r#"{{"error":{{"tool":"shell","code":"{code}","retryable":false}}}}"#,
        code = error_code_name(error)
    )
}

fn error_code_name(error: &dyn std::error::Error) -> String {
    if let Some(source) = error.source() {
        return error_code_name(source);
    }
    error
        .to_string()
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() || character == '_' {
                character
            } else {
                '_'
            }
        })
        .collect()
}

#[cfg(test)]
mod tests;
