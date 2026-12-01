use std::fmt;

use crate::Agent37TemplateError;

/// The name of an Agent37 template an instance is created from.
///
/// It may be a workspace or system template name, optionally pinned with `@version`, or another workspace's
/// public template as `{workspace}/{name}`.
#[derive(Debug, Clone, Eq, PartialEq, Hash)]
pub struct Agent37Template(String);

impl Agent37Template {
    const MAX_LEN: usize = 128;

    pub fn new(value: impl Into<String>) -> Result<Self, Agent37TemplateError> {
        let value = value.into();
        let well_formed = !value.is_empty()
            && value.len() <= Self::MAX_LEN
            && value
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'/' | b'@' | b':'));
        if well_formed {
            Ok(Self(value))
        } else {
            Err(Agent37TemplateError)
        }
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for Agent37Template {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(formatter)
    }
}
