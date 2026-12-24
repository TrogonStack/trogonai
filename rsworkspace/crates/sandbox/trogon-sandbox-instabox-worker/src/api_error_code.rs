use std::fmt;

/// The machine-readable `error.code` of an InstaBox error response.
///
/// It is the only part of an error body the worker keeps, so upstream message text never reaches a log or reply.
#[derive(Debug, Clone, Eq, PartialEq)]
pub struct ApiErrorCode(String);

impl ApiErrorCode {
    pub fn parse(body: &[u8]) -> Option<Self> {
        let value: serde_json::Value = serde_json::from_slice(body).ok()?;
        let code = value["error"]["code"].as_str().or_else(|| value["error"].as_str())?;
        Self::from_code(code)
    }

    pub(crate) fn from_code(code: &str) -> Option<Self> {
        let well_formed = !code.is_empty()
            && code.len() <= 64
            && code
                .bytes()
                .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_');
        well_formed.then(|| Self(code.to_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for ApiErrorCode {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(formatter)
    }
}
