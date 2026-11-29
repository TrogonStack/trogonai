//! What a `401` from an MCP server says about how to authenticate against it.
//!
//! The parser is deliberately forgiving about everything except the quoting.
//! A header can carry several challenges for several schemes and a proxy may
//! have rewritten the spacing, so anything that is not a `Bearer` parameter is
//! stepped over rather than refused; an unterminated quoted string is refused,
//! because there is no way to tell where the value was meant to end.

/// What a server's refusal said about authenticating.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct Challenge {
    /// Where the server publishes its protected-resource metadata.
    pub resource_metadata: Option<String>,
    /// The scope the server would have accepted.
    pub scope: Option<String>,
    /// Whether the refusal was about scope rather than about identity.
    pub insufficient_scope: bool,
}

/// A `WWW-Authenticate` value that cannot be read.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, thiserror::Error)]
#[error("the WWW-Authenticate challenge is malformed")]
pub struct InvalidChallengeError;

/// Joins every `WWW-Authenticate` value in a response into one challenge list.
///
/// A server may send the header once or several times and both mean the same
/// thing, so they are joined the way one header carrying several challenges
/// would have been written. Nothing is returned when the response carried none.
pub fn collect_authenticate_header<'header, I>(headers: I) -> Option<String>
where
    I: IntoIterator<Item = (&'header str, &'header str)>,
{
    let mut joined: Option<String> = None;
    for (name, value) in headers {
        if !name.eq_ignore_ascii_case("www-authenticate") {
            continue;
        }
        let value = value.trim_matches([' ', '\t', '\r', '\n']);
        match joined.as_mut() {
            Some(out) => {
                out.push_str(", ");
                out.push_str(value);
            }
            None => joined = Some(String::from(value)),
        }
    }
    joined
}

/// Reads the `Bearer` parameters out of a `WWW-Authenticate` value.
///
/// A header with no `Bearer` challenge in it is not a failure: it is a server
/// asking for some scheme this client does not implement, and the empty
/// challenge that comes back says exactly that.
///
/// # Errors
///
/// [`InvalidChallengeError`] when a parameter value opens a quoted string that never
/// closes, or ends on a trailing backslash.
pub fn parse_challenge(value: &str) -> Result<Challenge, InvalidChallengeError> {
    let mut result = Challenge::default();
    let bytes = value.as_bytes();
    let Some(mut cursor) = find_bearer_parameters(bytes) else {
        return Ok(result);
    };
    while cursor < bytes.len() {
        while matches!(bytes.get(cursor), Some(b' ' | b'\t' | b',')) {
            cursor += 1;
        }
        let key_start = cursor;
        while matches!(bytes.get(cursor), Some(byte) if byte.is_ascii_alphanumeric() || *byte == b'_' || *byte == b'-')
        {
            cursor += 1;
        }
        if cursor == key_start {
            break;
        }
        let key = &bytes[key_start..cursor];
        while matches!(bytes.get(cursor), Some(b' ' | b'\t')) {
            cursor += 1;
        }
        if bytes.get(cursor) != Some(&b'=') {
            break;
        }
        cursor += 1;
        while matches!(bytes.get(cursor), Some(b' ' | b'\t')) {
            cursor += 1;
        }
        let parsed = parse_challenge_value(bytes, &mut cursor)?;
        if key.eq_ignore_ascii_case(b"resource_metadata") {
            result.resource_metadata = Some(parsed);
        } else if key.eq_ignore_ascii_case(b"scope") {
            result.scope = Some(parsed);
        } else if key.eq_ignore_ascii_case(b"error") && parsed == "insufficient_scope" {
            result.insufficient_scope = true;
        }
    }
    Ok(result)
}

/// Where the `Bearer` scheme's parameters start, if the header names it.
///
/// The scheme has to sit at the start of a challenge rather than inside some
/// other challenge's parameter value, which is what the byte before and the
/// byte after are checked for.
fn find_bearer_parameters(value: &[u8]) -> Option<usize> {
    const SCHEME: &[u8] = b"bearer";
    if value.len() < SCHEME.len() {
        return None;
    }
    for index in 0..=value.len() - SCHEME.len() {
        if !value[index..index + SCHEME.len()].eq_ignore_ascii_case(SCHEME) {
            continue;
        }
        if index > 0 && !matches!(value[index - 1], b',' | b' ' | b'\t') {
            continue;
        }
        let after = index + SCHEME.len();
        if !matches!(value.get(after), None | Some(b' ' | b'\t')) {
            continue;
        }
        return Some(after);
    }
    None
}

fn parse_challenge_value(input: &[u8], cursor: &mut usize) -> Result<String, InvalidChallengeError> {
    if *cursor >= input.len() {
        return Err(InvalidChallengeError);
    }
    if input[*cursor] != b'"' {
        let start = *cursor;
        while matches!(input.get(*cursor), Some(byte) if *byte != b',' && *byte != b' ') {
            *cursor += 1;
        }
        return decoded(&input[start..*cursor]);
    }

    *cursor += 1;
    let mut out = Vec::new();
    while *cursor < input.len() {
        let byte = input[*cursor];
        *cursor += 1;
        if byte == b'"' {
            return decoded(&out);
        }
        if byte == b'\\' {
            let escaped = *input.get(*cursor).ok_or(InvalidChallengeError)?;
            out.push(escaped);
            *cursor += 1;
        } else {
            out.push(byte);
        }
    }
    Err(InvalidChallengeError)
}

fn decoded(bytes: &[u8]) -> Result<String, InvalidChallengeError> {
    String::from_utf8(bytes.to_vec()).map_err(|_| InvalidChallengeError)
}

#[cfg(test)]
mod tests;
