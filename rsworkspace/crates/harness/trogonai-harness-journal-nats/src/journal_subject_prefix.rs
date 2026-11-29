use std::fmt;

/// The literal subject tokens every journal subject of one incarnation starts with.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct JournalSubjectPrefix(String);

/// Why a subject prefix was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum JournalSubjectPrefixError {
    /// The prefix, or one of its dot-separated tokens, is empty.
    #[error("journal subject prefix has an empty token")]
    EmptyToken,
    /// A token holds whitespace, a control character, or a wildcard.
    #[error("journal subject prefix must be literal tokens")]
    NotLiteral,
}

impl JournalSubjectPrefix {
    /// Validates one or more literal subject tokens.
    pub fn new(value: impl Into<String>) -> Result<Self, JournalSubjectPrefixError> {
        let value = value.into();
        for token in value.split('.') {
            if token.is_empty() {
                return Err(JournalSubjectPrefixError::EmptyToken);
            }
            if token
                .chars()
                .any(|c| c.is_whitespace() || c.is_control() || matches!(c, '*' | '>'))
            {
                return Err(JournalSubjectPrefixError::NotLiteral);
            }
        }
        Ok(Self(value))
    }

    /// The prefix.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for JournalSubjectPrefix {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_prefix_is_literal_tokens() {
        assert_eq!(
            JournalSubjectPrefix::new("journals.i1").unwrap().as_str(),
            "journals.i1"
        );
        for prefix in ["", "a..b", ".a", "a."] {
            assert_eq!(
                JournalSubjectPrefix::new(prefix),
                Err(JournalSubjectPrefixError::EmptyToken),
                "{prefix}"
            );
        }
        for prefix in ["a.*", "a.>", "a b"] {
            assert_eq!(
                JournalSubjectPrefix::new(prefix),
                Err(JournalSubjectPrefixError::NotLiteral),
                "{prefix}"
            );
        }
    }
}
