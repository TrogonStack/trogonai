use reqwest::header::HeaderValue;

use crate::Agent37ApiKeyError;

/// An Agent37 API key, held only as a sensitive `Authorization` header value.
#[derive(Clone)]
pub struct Agent37ApiKey(HeaderValue);

impl Agent37ApiKey {
    pub fn new(key: &str) -> Result<Self, Agent37ApiKeyError> {
        if key.is_empty() {
            return Err(Agent37ApiKeyError::Empty);
        }
        let mut header = HeaderValue::from_str(&format!("Bearer {key}")).map_err(|_| Agent37ApiKeyError::NotAHeader)?;
        header.set_sensitive(true);
        Ok(Self(header))
    }

    pub(crate) fn header(&self) -> HeaderValue {
        self.0.clone()
    }
}

impl std::fmt::Debug for Agent37ApiKey {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("Agent37ApiKey(..)")
    }
}
