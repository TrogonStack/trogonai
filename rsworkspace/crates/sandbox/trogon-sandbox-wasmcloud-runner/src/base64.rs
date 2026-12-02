const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
const PAD: char = '=';

fn symbol(index: u32) -> char {
    let masked = (index & 63) as usize;
    ALPHABET.get(masked).map_or(PAD, |b| char::from(*b))
}

/// Standard base64 with padding.
pub fn encode(data: &[u8]) -> String {
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let (n, symbols) = match *chunk {
            [a, b, c] => ((u32::from(a) << 16) | (u32::from(b) << 8) | u32::from(c), 4),
            [a, b] => ((u32::from(a) << 16) | (u32::from(b) << 8), 3),
            [a] => (u32::from(a) << 16, 2),
            _ => continue,
        };
        for i in 0..4 {
            if i < symbols {
                out.push(symbol(n >> (18 - 6 * i)));
            } else {
                out.push(PAD);
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::encode;

    #[test]
    fn rfc4648_vectors() {
        assert_eq!(encode(b""), "");
        assert_eq!(encode(b"f"), "Zg==");
        assert_eq!(encode(b"fo"), "Zm8=");
        assert_eq!(encode(b"foo"), "Zm9v");
        assert_eq!(encode(b"foob"), "Zm9vYg==");
        assert_eq!(encode(b"fooba"), "Zm9vYmE=");
        assert_eq!(encode(b"foobar"), "Zm9vYmFy");
    }

    #[test]
    fn uses_the_whole_alphabet_and_all_byte_values() {
        assert_eq!(encode(&[0xfb, 0xff, 0xbf]), "+/+/");
        let all: Vec<u8> = (0..=255).collect();
        let encoded = encode(&all);
        assert_eq!(encoded.len(), 344);
        assert!(encoded.ends_with("/w=="));
    }

    #[test]
    fn length_is_always_a_multiple_of_four() {
        for len in 0..40 {
            let data = vec![0xa5; len];
            assert_eq!(encode(&data).len() % 4, 0);
        }
    }
}
