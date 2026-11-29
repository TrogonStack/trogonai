//! Standard base64, the way the durable formats store bytes that are not text.

mod constants;
use constants::{ALPHABET, PAD};

/// Text that is not one unambiguous base64 encoding of any bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("not standard base64")]
pub struct NotBase64Error;

/// Encodes bytes, padded.
#[must_use]
pub fn encode(bytes: &[u8]) -> String {
    let mut encoded = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let (first, second, third) = (
            u32::from(chunk[0]),
            chunk.get(1).map_or(0, |byte| u32::from(*byte)),
            chunk.get(2).map_or(0, |byte| u32::from(*byte)),
        );
        let quantum = (first << 16) | (second << 8) | third;
        let symbol = |shift: u32| char::from(ALPHABET[(quantum >> shift) as usize & 0x3f]);
        encoded.push(symbol(18));
        encoded.push(symbol(12));
        encoded.push(if chunk.len() > 1 { symbol(6) } else { char::from(PAD) });
        encoded.push(if chunk.len() > 2 { symbol(0) } else { char::from(PAD) });
    }
    encoded
}

/// Encodes bytes with the URL-safe alphabet and no padding.
///
/// Session identifiers mint with this spelling so the token is a single path component.
#[must_use]
pub fn encode_url_safe_no_pad(bytes: &[u8]) -> String {
    const URL_ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut encoded = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let (first, second, third) = (
            u32::from(chunk[0]),
            chunk.get(1).map_or(0, |byte| u32::from(*byte)),
            chunk.get(2).map_or(0, |byte| u32::from(*byte)),
        );
        let quantum = (first << 16) | (second << 8) | third;
        let symbol = |shift: u32| char::from(URL_ALPHABET[(quantum >> shift) as usize & 0x3f]);
        encoded.push(symbol(18));
        encoded.push(symbol(12));
        if chunk.len() > 1 {
            encoded.push(symbol(6));
        }
        if chunk.len() > 2 {
            encoded.push(symbol(0));
        }
    }
    encoded
}

/// Decodes padded base64, refusing anything that could have been written down
/// more than one way.
///
/// # Errors
///
/// Returns [`NotBase64Error`] for a length that is not a multiple of four, a symbol
/// outside the alphabet, padding anywhere but the end, or a final quantum whose
/// unused bits are not zero.
pub fn decode(text: &str) -> Result<Vec<u8>, NotBase64Error> {
    let text = text.as_bytes();
    if !text.len().is_multiple_of(4) {
        return Err(NotBase64Error);
    }
    let mut decoded = Vec::with_capacity(text.len() / 4 * 3);
    let mut quanta = text.as_chunks::<4>().0.iter().peekable();
    while let Some(quantum) = quanta.next() {
        let last = quanta.peek().is_none();
        let padding = if last {
            quantum.iter().filter(|byte| **byte == PAD).count()
        } else {
            0
        };
        if padding > 2 || quantum[..4 - padding].contains(&PAD) {
            return Err(NotBase64Error);
        }
        let mut bits: u32 = 0;
        for symbol in &quantum[..4 - padding] {
            bits = (bits << 6) | u32::from(symbol_value(*symbol)?);
        }
        bits <<= 6 * u32::try_from(padding).expect("padding is at most two");
        let bytes = [(bits >> 16) as u8, (bits >> 8) as u8, bits as u8];
        if bytes[3 - padding..].iter().any(|byte| *byte != 0) {
            return Err(NotBase64Error);
        }
        decoded.extend_from_slice(&bytes[..3 - padding]);
    }
    Ok(decoded)
}

/// What the alphabet numbers this symbol.
fn symbol_value(symbol: u8) -> Result<u8, NotBase64Error> {
    match symbol {
        b'A'..=b'Z' => Ok(symbol - b'A'),
        b'a'..=b'z' => Ok(symbol - b'a' + 26),
        b'0'..=b'9' => Ok(symbol - b'0' + 52),
        b'+' => Ok(62),
        b'/' => Ok(63),
        _ => Err(NotBase64Error),
    }
}

#[cfg(test)]
mod tests;
