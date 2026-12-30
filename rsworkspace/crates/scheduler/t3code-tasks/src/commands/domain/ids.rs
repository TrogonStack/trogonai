use std::fmt;

use crate::constants::MAX_ID_BYTES;

/// Why an id was refused. Never echoes the value.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum IdError {
    #[error("{field} cannot be empty")]
    Empty { field: &'static str },
    #[error("{field} is longer than {MAX_ID_BYTES} bytes")]
    TooLong { field: &'static str },
    #[error("{field} cannot contain control characters")]
    ContainsControlCharacter { field: &'static str },
}

fn bounded(field: &'static str, raw: &str) -> Result<String, IdError> {
    if raw.is_empty() {
        return Err(IdError::Empty { field });
    }
    if raw.len() > MAX_ID_BYTES {
        return Err(IdError::TooLong { field });
    }
    if raw.chars().any(char::is_control) {
        return Err(IdError::ContainsControlCharacter { field });
    }
    Ok(raw.to_owned())
}

macro_rules! text_id {
    ($(#[$meta:meta])* $name:ident, $field:literal) => {
        $(#[$meta])*
        #[derive(Debug, Clone, PartialEq, Eq, Hash)]
        pub struct $name(String);

        impl $name {
            pub fn parse(raw: impl AsRef<str>) -> Result<Self, IdError> {
                bounded($field, raw.as_ref()).map(Self)
            }

            pub fn as_str(&self) -> &str {
                &self.0
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&self.0)
            }
        }
    };
}

text_id!(
    /// Chosen by the owner, unique within the owner's namespace.
    TaskId,
    "task_id"
);
text_id!(ProjectId, "project_id");
text_id!(ThreadId, "thread_id");
text_id!(
    /// Chosen by whoever starts the run.
    RunId,
    "run_id"
);
