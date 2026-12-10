use crate::constants::MAX_SIGNING_INPUT_BYTES;

/// The JWS signing input, `BASE64URL(header) || '.' || BASE64URL(payload)`,
/// exactly as the signature must cover it. Bounded so a caller cannot make a
/// provider hash an arbitrary document.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SigningInput(Vec<u8>);

impl SigningInput {
    pub fn new(bytes: Vec<u8>) -> Result<Self, SigningInputError> {
        if bytes.is_empty() || bytes.len() > MAX_SIGNING_INPUT_BYTES {
            return Err(SigningInputError);
        }
        Ok(Self(bytes))
    }

    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("signing input must be non-empty and at most {MAX_SIGNING_INPUT_BYTES} bytes")]
pub struct SigningInputError;
