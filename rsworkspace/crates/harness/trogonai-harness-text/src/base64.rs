//! Standard base64, the way the durable formats store bytes that are not text.

use std::fmt;

/// The standard alphabet, in the order the encoding numbers it.
const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// The character that fills out a final quantum.
const PAD: u8 = b'=';

/// Text that is not one unambiguous base64 encoding of any bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NotBase64;

impl fmt::Display for NotBase64 {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("not standard base64")
    }
}

impl std::error::Error for NotBase64 {}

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
/// Returns [`NotBase64`] for a length that is not a multiple of four, a symbol
/// outside the alphabet, padding anywhere but the end, or a final quantum whose
/// unused bits are not zero.
pub fn decode(text: &str) -> Result<Vec<u8>, NotBase64> {
    let text = text.as_bytes();
    if !text.len().is_multiple_of(4) {
        return Err(NotBase64);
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
            return Err(NotBase64);
        }
        let mut bits: u32 = 0;
        for symbol in &quantum[..4 - padding] {
            bits = (bits << 6) | u32::from(symbol_value(*symbol)?);
        }
        bits <<= 6 * u32::try_from(padding).expect("padding is at most two");
        let bytes = [(bits >> 16) as u8, (bits >> 8) as u8, bits as u8];
        if bytes[3 - padding..].iter().any(|byte| *byte != 0) {
            return Err(NotBase64);
        }
        decoded.extend_from_slice(&bytes[..3 - padding]);
    }
    Ok(decoded)
}

/// What the alphabet numbers this symbol.
fn symbol_value(symbol: u8) -> Result<u8, NotBase64> {
    match symbol {
        b'A'..=b'Z' => Ok(symbol - b'A'),
        b'a'..=b'z' => Ok(symbol - b'a' + 26),
        b'0'..=b'9' => Ok(symbol - b'0' + 52),
        b'+' => Ok(62),
        b'/' => Ok(63),
        _ => Err(NotBase64),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bytes_come_back_as_the_bytes_they_went_in_as() {
        for bytes in [
            b"".as_slice(),
            b"f",
            b"fo",
            b"foo",
            b"foob",
            b"fooba",
            b"foobar",
            &[0x00, 0xff, 0x80, 0x7f],
        ] {
            assert_eq!(decode(&encode(bytes)), Ok(bytes.to_vec()), "{bytes:?}");
        }
    }

    #[test]
    fn the_encoding_is_the_standard_one() {
        assert_eq!(encode(b""), "");
        assert_eq!(encode(b"f"), "Zg==");
        assert_eq!(encode(b"fo"), "Zm8=");
        assert_eq!(encode(b"foo"), "Zm9v");
        assert_eq!(encode(b"foobar"), "Zm9vYmFy");
        assert_eq!(encode(&[0xfb, 0xff]), "+/8=");
    }

    #[test]
    fn url_safe_no_pad_swaps_the_alphabet_and_drops_padding() {
        assert_eq!(encode_url_safe_no_pad(b""), "");
        assert_eq!(encode_url_safe_no_pad(b"f"), "Zg");
        assert_eq!(encode_url_safe_no_pad(b"fo"), "Zm8");
        assert_eq!(encode_url_safe_no_pad(b"foo"), "Zm9v");
        assert_eq!(encode_url_safe_no_pad(b"foob"), "Zm9vYg");
        assert_eq!(encode_url_safe_no_pad(&[0xfb, 0xff]), "-_8");
        assert_eq!(encode_url_safe_no_pad(&[0xfb, 0xff, 0xbf]), "-_-_");
        assert_eq!(encode_url_safe_no_pad(&[0; 9]), "AAAAAAAAAAAA");
        assert_eq!(encode_url_safe_no_pad(&[0; 16]), "AAAAAAAAAAAAAAAAAAAAAA");
    }

    #[test]
    fn text_that_could_mean_two_things_is_not_read_as_either() {
        assert_eq!(decode("Zh=="), Err(NotBase64));
        assert_eq!(decode("Zm9="), Err(NotBase64));
    }

    #[test]
    fn text_that_is_not_an_encoding_at_all_is_refused() {
        assert_eq!(decode("Zg="), Err(NotBase64));
        assert_eq!(decode("Zg"), Err(NotBase64));
        assert_eq!(decode("Zg=="), Ok(b"f".to_vec()));
        assert_eq!(decode("Z g="), Err(NotBase64));
        assert_eq!(decode("Zm9v\n"), Err(NotBase64));
        assert_eq!(decode("Zg==Zg=="), Err(NotBase64));
        assert_eq!(decode("Z-9v"), Err(NotBase64));
        assert_eq!(decode("===="), Err(NotBase64));
    }
}
