use std::fmt;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum LiveKitApiKeyError {
    #[error("api_key must not be empty")]
    Empty,
}

/// The LiveKit API key, which LiveKit places in the `iss` claim of every webhook token.
///
/// It is an identifier, not a secret, so it is shown in `Debug` and `Display`.
#[derive(Clone, PartialEq, Eq)]
pub struct LiveKitApiKey(String);

impl LiveKitApiKey {
    pub fn new(value: impl AsRef<str>) -> Result<Self, LiveKitApiKeyError> {
        let value = value.as_ref().trim();
        if value.is_empty() {
            return Err(LiveKitApiKeyError::Empty);
        }
        Ok(Self(value.to_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for LiveKitApiKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "LiveKitApiKey({})", self.0)
    }
}

impl fmt::Display for LiveKitApiKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[cfg(test)]
mod tests;
