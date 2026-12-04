//! Query strings on OAuth redirect targets.

use crate::secret::SecretBytes;

/// Reads one query parameter out of a redirect target's query half.
pub(crate) fn query_value(query: &str, key: &str) -> Result<Option<SecretBytes>, QueryError> {
    for pair in query.split('&') {
        let Some((name, value)) = pair.split_once('=') else {
            continue;
        };
        if name != key {
            continue;
        }
        return percent_decode(value).map(Some);
    }
    Ok(None)
}

/// Percent-decodes one query value.
pub(crate) fn percent_decode(value: &str) -> Result<SecretBytes, QueryError> {
    let bytes = value.as_bytes();
    let mut out = SecretBytes::empty();
    out.reserve(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            let high = bytes
                .get(index + 1)
                .and_then(|byte| hex_digit(*byte))
                .ok_or(QueryError::Invalid)?;
            let low = bytes
                .get(index + 2)
                .and_then(|byte| hex_digit(*byte))
                .ok_or(QueryError::Invalid)?;
            out.push((high << 4) | low);
            index += 3;
        } else {
            out.push(if bytes[index] == b'+' { b' ' } else { bytes[index] });
            index += 1;
        }
    }
    if out.is_empty() {
        return Err(QueryError::Invalid);
    }
    Ok(out)
}

/// Why a redirect query could not be read.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub(crate) enum QueryError {
    /// A parameter was missing, empty, or malformed.
    #[error("the redirect query was not well formed")]
    Invalid,
}

const fn hex_digit(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}
