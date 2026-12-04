pub(crate) mod constants;

use constants::K8S_LABEL_VALUE_MAX_LEN;

/// Whether `value` is a non-empty Kubernetes label value: at most 63 characters of ASCII letters, digits, `-`, `_`
/// and `.`, beginning and ending with a letter or digit. The API server rejects a selector naming any other.
pub(crate) fn is_label_value(value: &str) -> bool {
    let bytes = value.as_bytes();
    match (bytes.first(), bytes.last()) {
        (Some(first), Some(last)) => {
            bytes.len() <= K8S_LABEL_VALUE_MAX_LEN
                && first.is_ascii_alphanumeric()
                && last.is_ascii_alphanumeric()
                && bytes
                    .iter()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests;
