use std::fmt;

use trogon_object_id::{ObjectId, ParseError};
use uuid::Uuid;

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

/// Why an object id was refused. Never echoes the value.
#[derive(Debug, thiserror::Error)]
#[error("id must be written {expected}")]
pub struct ObjectIdError {
    expected: &'static str,
    #[source]
    source: ParseError,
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

text_id!(ProjectId, "project_id");
text_id!(ThreadId, "thread_id");

/// Names a task within its owner's namespace, written `tsk_<uuid>`.
///
/// Prefixes are scoped to a bounded context: Board tasks are also `tsk_`, but
/// followed by a ULID.
#[derive(Debug, Clone, PartialEq, Eq, Hash, ObjectId)]
#[object_id(prefix = "tsk")]
#[repr(transparent)]
pub struct TaskId(Uuid);

impl TaskId {
    pub fn parse(raw: &str) -> Result<Self, ObjectIdError> {
        raw.parse().map_err(|source| ObjectIdError {
            expected: "tsk_<uuid>",
            source,
        })
    }

    /// The UUID as 32 lowercase hex digits, which names the task in subjects and
    /// row keys. Changing this form orphans every stored task.
    pub fn storage_key(&self) -> String {
        self.0.as_simple().to_string()
    }
}

/// Names a run, chosen by whoever starts it and written `run_<uuid>`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, ObjectId)]
#[object_id(prefix = "run")]
#[repr(transparent)]
pub struct RunId(Uuid);

impl RunId {
    pub fn parse(raw: &str) -> Result<Self, ObjectIdError> {
        raw.parse().map_err(|source| ObjectIdError {
            expected: "run_<uuid>",
            source,
        })
    }
}
