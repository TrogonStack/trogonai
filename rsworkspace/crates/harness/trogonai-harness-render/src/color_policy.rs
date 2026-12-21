//! Color removal for directly appended trogonai-generated terminal presentation.

pub(crate) fn without_sgr_colors(bytes: &[u8]) -> Vec<u8> {
    let mut output = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes.get(index..index + 2) != Some(b"\x1b[") {
            output.push(bytes[index]);
            index += 1;
            continue;
        }
        let parameters = index + 2;
        let mut end = parameters;
        while bytes
            .get(end)
            .is_some_and(|byte| byte.is_ascii_digit() || matches!(byte, b';' | b':'))
        {
            end += 1;
        }
        if bytes.get(end) != Some(&b'm') {
            output.push(bytes[index]);
            index += 1;
            continue;
        }
        let parts: Vec<_> = bytes[parameters..end].split(|byte| *byte == b';').collect();
        let mut kept = Vec::new();
        let mut part = 0;
        while part < parts.len() {
            let token = parts[part];
            let code = number(token.split(|byte| *byte == b':').next().unwrap_or_default());
            match code {
                Some(30..=37 | 39..=47 | 49 | 59 | 90..=97 | 100..=107) => part += 1,
                Some(38 | 48 | 58) => {
                    if token.contains(&b':') {
                        part += 1;
                    } else {
                        part += match parts.get(part + 1).and_then(|value| number(value)) {
                            Some(2) => 5,
                            Some(5) => 3,
                            _ => 1,
                        };
                    }
                }
                _ => {
                    kept.push(token);
                    part += 1;
                }
            }
        }
        if !kept.is_empty() {
            output.extend_from_slice(b"\x1b[");
            for (number, token) in kept.iter().enumerate() {
                if number != 0 {
                    output.push(b';');
                }
                output.extend_from_slice(token);
            }
            output.push(b'm');
        }
        index = end + 1;
    }
    output
}

fn number(bytes: &[u8]) -> Option<u16> {
    if bytes.is_empty() || !bytes.iter().all(u8::is_ascii_digit) {
        return None;
    }
    bytes.iter().try_fold(0_u16, |value, byte| {
        value.checked_mul(10)?.checked_add(u16::from(byte.checked_sub(b'0')?))
    })
}

#[cfg(test)]
mod tests;
