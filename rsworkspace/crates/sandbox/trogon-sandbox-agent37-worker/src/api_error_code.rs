use std::fmt;

/// The machine-readable `error.code` of an Agent37 error response, or the flat `error` string the exec host
/// sends. It is the only part of an error body the
/// worker keeps, so the message text never reaches a log or a reply.
#[derive(Debug, Clone, Eq, PartialEq)]
pub struct ApiErrorCode(String);

impl ApiErrorCode {
    pub fn parse(body: &[u8]) -> Option<Self> {
        let value: serde_json::Value = serde_json::from_slice(body).ok()?;
        let code = value["error"]["code"].as_str().or_else(|| value["error"].as_str())?;
        let well_formed =
            !code.is_empty() && code.len() <= 64 && code.bytes().all(|byte| byte.is_ascii_lowercase() || byte == b'_');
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
