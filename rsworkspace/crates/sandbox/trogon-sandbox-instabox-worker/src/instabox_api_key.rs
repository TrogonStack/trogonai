use std::fmt;

use crate::InstaboxApiKeyError;

/// A secret InstaBox API key.
///
/// `Debug` redacts the value so a key cannot leak through a log line or an error.
#[derive(Clone, Eq, PartialEq)]
pub struct InstaboxApiKey(String);

impl InstaboxApiKey {
    pub fn new(value: impl Into<String>) -> Result<Self, InstaboxApiKeyError> {
        let value = value.into();
        if value.is_empty() {
            return Err(InstaboxApiKeyError::Empty);
        }
        if reqwest::header::HeaderValue::from_str(&value).is_err() {
            return Err(InstaboxApiKeyError::NotAHeader);
        }
        Ok(Self(value))
    }

    pub(crate) fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for InstaboxApiKey {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("InstaboxApiKey([REDACTED])")
    }
}
