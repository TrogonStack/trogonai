use serde_json::Value as JsonValue;

pub(crate) const MAX_SAFE_INTEGER: u64 = (1_u64 << 53) - 1;
pub(crate) const MAX_CANONICAL_DEPTH: usize = 512;

fn u32_bytes(value: usize) -> std::result::Result<[u8; 4], CanonicalError> {
    let value = u32::try_from(value).map_err(|_| CanonicalError("length exceeds u32"))?;
    Ok(value.to_be_bytes())
}

pub(crate) fn push_field(
    out: &mut Vec<u8>,
    bytes: &[u8],
) -> std::result::Result<(), CanonicalError> {
    out.extend_from_slice(&u32_bytes(bytes.len())?);
    out.extend_from_slice(bytes);
    Ok(())
}

/// Strict canonical binary encoding of a JSON-compatible value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CanonicalError(pub &'static str);

impl std::fmt::Display for CanonicalError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0)
    }
}

impl std::error::Error for CanonicalError {}

fn validate_float(value: f64) -> std::result::Result<f64, CanonicalError> {
    if !value.is_finite() {
        return Err(CanonicalError("non-finite number"));
    }
    if value == 0.0 {
        return Ok(0.0);
    }
    if value.fract() == 0.0 && value.abs() > MAX_SAFE_INTEGER as f64 {
        return Err(CanonicalError("unsafe integer"));
    }
    Ok(value)
}

fn number_to_f64(number: &serde_json::Number) -> std::result::Result<f64, CanonicalError> {
    if let Some(value) = number.as_u64() {
        if value > MAX_SAFE_INTEGER {
            return Err(CanonicalError("unsafe integer"));
        }
        return Ok(value as f64);
    }
    if let Some(value) = number.as_i64() {
        if value.unsigned_abs() > MAX_SAFE_INTEGER {
            return Err(CanonicalError("unsafe integer"));
        }
        return Ok(value as f64);
    }
    validate_float(number.as_f64().ok_or(CanonicalError("invalid number"))?)
}

fn canonical_encode_into(
    value: &JsonValue,
    out: &mut Vec<u8>,
    depth: usize,
) -> std::result::Result<(), CanonicalError> {
    if depth > MAX_CANONICAL_DEPTH {
        return Err(CanonicalError("value exceeds maximum nesting depth"));
    }
    match value {
        JsonValue::Null => out.push(0x00),
        JsonValue::Bool(false) => out.push(0x01),
        JsonValue::Bool(true) => out.push(0x02),
        JsonValue::Number(number) => {
            out.push(0x03);
            let number = number_to_f64(number)?;
            out.extend_from_slice(&number.to_bits().to_be_bytes());
        }
        JsonValue::String(string) => {
            out.push(0x04);
            push_field(out, string.as_bytes())?;
        }
        JsonValue::Array(values) => {
            out.push(0x05);
            out.extend_from_slice(&u32_bytes(values.len())?);
            for value in values {
                canonical_encode_into(value, out, depth + 1)?;
            }
        }
        JsonValue::Object(map) => {
            let mut entries: Vec<(&[u8], &JsonValue)> = map
                .iter()
                .map(|(key, value)| (key.as_bytes(), value))
                .collect();
            entries.sort_by(|left, right| left.0.cmp(right.0));
            for pair in entries.windows(2) {
                if pair[0].0 == pair[1].0 {
                    return Err(CanonicalError("duplicate object key"));
                }
            }
            out.push(0x06);
            out.extend_from_slice(&u32_bytes(entries.len())?);
            for (key, value) in entries {
                push_field(out, key)?;
                canonical_encode_into(value, out, depth + 1)?;
            }
        }
    }
    Ok(())
}

pub fn canonical_encode(value: &JsonValue) -> std::result::Result<Vec<u8>, CanonicalError> {
    let mut out = Vec::new();
    canonical_encode_into(value, &mut out, 0)?;
    Ok(out)
}
