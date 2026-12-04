use crate::constants::{ALPHABET, PAD};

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
mod tests;
