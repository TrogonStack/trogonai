use std::fmt;

use crate::InstaboxTemplateError;

/// The InstaBox template every machine is created from.
#[derive(Debug, Clone, Eq, PartialEq, Hash)]
pub struct InstaboxTemplate(String);

impl InstaboxTemplate {
    const MAX_LEN: usize = 128;

    pub fn new(value: impl Into<String>) -> Result<Self, InstaboxTemplateError> {
        let value = value.into();
        let well_formed = !value.is_empty()
            && value.len() <= Self::MAX_LEN
            && value
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'/' | b'@' | b':'));
        if well_formed {
            Ok(Self(value))
        } else {
            Err(InstaboxTemplateError)
        }
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for InstaboxTemplate {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(formatter)
    }
}
