use std::fmt;

/// The name of the JetStream stream holding one incarnation of the journals.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct JournalStreamName(String);

/// Why a stream name was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum JournalStreamNameError {
    /// The name is empty or longer than JetStream accepts.
    #[error("journal stream name must be 1 to 255 bytes")]
    Length,
    /// The name holds whitespace, a control character, or one of `. * > / \`.
    #[error("journal stream name holds a character JetStream refuses")]
    Character,
}

impl JournalStreamName {
    /// Validates a JetStream stream name.
    pub fn new(value: impl Into<String>) -> Result<Self, JournalStreamNameError> {
        let value = value.into();
        if value.is_empty() || value.len() > 255 {
            return Err(JournalStreamNameError::Length);
        }
        if value
            .chars()
            .any(|c| c.is_whitespace() || c.is_control() || matches!(c, '.' | '*' | '>' | '/' | '\\'))
        {
            return Err(JournalStreamNameError::Character);
        }
        Ok(Self(value))
    }

    /// The stream name.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for JournalStreamName {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

#[cfg(test)]
mod tests;
