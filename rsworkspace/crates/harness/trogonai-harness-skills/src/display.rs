//! Reading a skill name back out of generated model output.

use crate::contract::{MAX_NAME_BYTES, invalid_skill_name_cause};
use crate::invocation::DISCOVERY_MODEL_NOTICE;

mod constants;
pub use constants::CONTENT_NAME_PREFIX;

/// Returns a name borrowed from `buffer` for display only, never skill resolution.
#[must_use]
pub fn display_name_from_output<'a>(output: &str, buffer: &'a mut [u8; MAX_NAME_BYTES]) -> Option<&'a str> {
    let content = output.strip_prefix(DISCOVERY_MODEL_NOTICE).unwrap_or(output);
    if !content.starts_with(CONTENT_NAME_PREFIX) {
        return None;
    }
    let rest = &content[CONTENT_NAME_PREFIX.len()..];
    let scan_end = rest.len().min(MAX_NAME_BYTES * 6 + 1);
    let end = rest.as_bytes()[..scan_end].iter().position(|byte| *byte == b'"')?;
    let after_quote = &rest[end..];
    if !after_quote.starts_with("\" location=\"") && !after_quote.starts_with("\" resource=\"") {
        return None;
    }
    decode_encoded_name(&rest[..end], buffer)
}

fn decode_encoded_name<'a>(encoded: &str, buffer: &'a mut [u8]) -> Option<&'a str> {
    let mut cursor = 0;
    let mut written = 0;
    let encoded_bytes = encoded.as_bytes();
    while cursor < encoded_bytes.len() {
        if encoded_bytes[cursor] == b'&' {
            let decoded = decode_entity(&encoded[cursor..])?;
            cursor += decoded.0;
            if written + decoded.1.len() > buffer.len() {
                return None;
            }
            buffer[written..written + decoded.1.len()].copy_from_slice(decoded.1);
            written += decoded.1.len();
        } else {
            if encoded_bytes[cursor] == b'<' || encoded_bytes[cursor] == b'>' {
                return None;
            }
            if written + 1 > buffer.len() {
                return None;
            }
            buffer[written] = encoded_bytes[cursor];
            written += 1;
            cursor += 1;
        }
    }
    let name = std::str::from_utf8(&buffer[..written]).ok()?;
    if invalid_skill_name_cause(name.as_bytes()).is_some() {
        return None;
    }
    Some(name)
}

fn decode_entity(encoded: &str) -> Option<(usize, &'static [u8])> {
    const ENTITIES: [(&str, &[u8]); 7] = [
        ("&amp;", b"&"),
        ("&lt;", b"<"),
        ("&gt;", b">"),
        ("&quot;", b"\""),
        ("&#x85;", b"\xc2\x85"),
        ("&#x2028;", b"\xe2\x80\xa8"),
        ("&#x2029;", b"\xe2\x80\xa9"),
    ];
    for (entity, decoded) in ENTITIES {
        if encoded.starts_with(entity) {
            return Some((entity.len(), decoded));
        }
    }
    None
}

#[cfg(test)]
mod tests;
