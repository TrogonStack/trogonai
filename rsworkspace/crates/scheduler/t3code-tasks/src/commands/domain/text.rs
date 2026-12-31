use std::fmt;

use crate::constants::{MAX_PROMPT_BYTES, MAX_RUN_ERROR_BYTES, MAX_TITLE_BYTES};

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum TextError {
    #[error("{field} cannot be blank")]
    Blank { field: &'static str },
    #[error("{field} is longer than {limit} bytes")]
    TooLong { field: &'static str, limit: usize },
}

fn bounded(field: &'static str, limit: usize, raw: &str) -> Result<String, TextError> {
    if raw.trim().is_empty() {
        return Err(TextError::Blank { field });
    }
    if raw.len() > limit {
        return Err(TextError::TooLong { field, limit });
    }
    Ok(raw.to_owned())
}

macro_rules! text {
    ($(#[$meta:meta])* $name:ident, $field:literal, $limit:expr) => {
        $(#[$meta])*
        #[derive(Clone, PartialEq, Eq)]
        pub struct $name(String);

        impl $name {
            pub fn parse(raw: impl AsRef<str>) -> Result<Self, TextError> {
                bounded($field, $limit, raw.as_ref()).map(Self)
            }

            pub fn as_str(&self) -> &str {
                &self.0
            }
        }

        /// Redacted: owner text never reaches a log.
        impl fmt::Debug for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                write!(f, "{}({} bytes)", stringify!($name), self.0.len())
            }
        }
    };
}

text!(TaskTitle, "title", MAX_TITLE_BYTES);
text!(TaskPrompt, "prompt", MAX_PROMPT_BYTES);
text!(
    /// Why a run failed.
    RunError,
    "error",
    MAX_RUN_ERROR_BYTES
);
