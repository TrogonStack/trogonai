//! Opaque, non-empty identifiers.

pub use crate::constants::{MAX_CONTRACT_ID_BYTES, MAX_SESSION_ID_BYTES, MAX_WORK_ID_BYTES};
use std::fmt;

use serde::{Deserialize, Serialize};

/// Rejected construction of an identifier.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum IdError {
    /// The candidate held no characters.
    #[error("{kind} id must not be empty")]
    Empty {
        /// Identifier flavor that was being built.
        kind: &'static str,
    },
    /// The candidate was longer than this flavor of identifier may be.
    #[error("{kind} id must not exceed {limit} bytes")]
    TooLong {
        /// Identifier flavor that was being built.
        kind: &'static str,
        /// The longest this flavor may be, in bytes.
        limit: usize,
    },
    /// The candidate held something this flavor of identifier may not hold.
    #[error("{kind} id must not be {reason}")]
    NotAName {
        /// Identifier flavor that was being built.
        kind: &'static str,
        /// What is wrong with it.
        reason: &'static str,
    },
}

macro_rules! string_id {
    ($(#[$meta:meta])* $name:ident, $label:literal) => {
        string_id!($(#[$meta])* $name, $label, anything_non_empty);
    };
    ($(#[$meta:meta])* $name:ident, $label:literal, $check:ident) => {
        $(#[$meta])*
        #[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize)]
        #[serde(transparent)]
        pub struct $name(String);

        impl<'de> Deserialize<'de> for $name {
            fn deserialize<D: serde::Deserializer<'de>>(source: D) -> Result<Self, D::Error> {
                Self::new(String::deserialize(source)?).map_err(serde::de::Error::custom)
            }
        }

        impl $name {
            /// Wraps a string this flavor of identifier accepts.
            pub fn new(raw: impl Into<String>) -> Result<Self, IdError> {
                let raw = raw.into();
                if raw.is_empty() {
                    return Err(IdError::Empty { kind: $label });
                }
                $check(&raw, $label)?;
                Ok(Self(raw))
            }

            /// Borrows the underlying text.
            #[must_use]
            pub fn as_str(&self) -> &str {
                &self.0
            }

            /// Unwraps into the owned text.
            #[must_use]
            pub fn into_string(self) -> String {
                self.0
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&self.0)
            }
        }

        impl TryFrom<String> for $name {
            type Error = IdError;

            fn try_from(raw: String) -> Result<Self, Self::Error> {
                Self::new(raw)
            }
        }

        impl AsRef<str> for $name {
            fn as_ref(&self) -> &str {
                &self.0
            }
        }
    };
}

/// Every identifier is non-empty; this flavor asks for nothing more.
fn anything_non_empty(_raw: &str, _label: &'static str) -> Result<(), IdError> {
    Ok(())
}

/// Whether this text could be the name of one session's directory.
///
/// Alphanumeric, `.`, `_` and `-` only, which leaves out every separator on
/// every platform the runtime runs on, and neither `.` nor `..`, which name a directory
/// that already exists.
fn a_directory_could_be_called_this(raw: &str, label: &'static str) -> Result<(), IdError> {
    if raw.len() > MAX_SESSION_ID_BYTES {
        return Err(IdError::TooLong {
            kind: label,
            limit: MAX_SESSION_ID_BYTES,
        });
    }
    if raw == "." || raw == ".." {
        return Err(IdError::NotAName {
            kind: label,
            reason: "a directory that already exists",
        });
    }
    if !raw
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
    {
        return Err(IdError::NotAName {
            kind: label,
            reason: "anything but letters, digits, and `.`, `_` or `-`",
        });
    }
    Ok(())
}

string_id!(
    /// Identity of a persisted conversation.
    ///
    /// Also the name of the directory that conversation lives in, which is why
    /// it is narrower than the other identifiers here: it arrives back from a
    /// resume flag, a stored pointer, or a directory listing, and by the time it
    /// is joined onto the sessions directory nobody remembers where it came
    /// from. One that could name somewhere else cannot be built.
    SessionId,
    "session",
    a_directory_could_be_called_this
);
string_id!(
    /// Provider-assigned identity of a single tool invocation.
    ToolCallId,
    "tool call"
);
string_id!(
    /// Registered name of a tool, as advertised to the model.
    ToolName,
    "tool name"
);
string_id!(
    /// Provider-qualified model slug, such as `anthropic/claude-opus-4`.
    ModelId,
    "model"
);
string_id!(
    /// Identity of a spawned subagent.
    ///
    /// A subagent's identity names the directory its session is stored in, so
    /// it is held to the same shape a session identity is.
    SubagentId,
    "subagent",
    a_directory_could_be_called_this
);
string_id!(
    /// Identity of a configured agent mode, such as `ask` or `auto`.
    ModeId,
    "mode"
);
string_id!(
    /// Identity of a configured MCP server.
    McpServerId,
    "mcp server"
);

/// Whether this text could be a join key.
///
/// It travels in event envelopes and gets compared byte for byte against what a
/// turn already carries, so it has to be short enough to store beside every turn
/// and free of the one byte that would truncate it on its way through anything
/// that treats text as C strings.
fn a_join_key_could_be_called_this(raw: &str, label: &'static str) -> Result<(), IdError> {
    if raw.len() > MAX_WORK_ID_BYTES {
        return Err(IdError::TooLong {
            kind: label,
            limit: MAX_WORK_ID_BYTES,
        });
    }
    if raw.contains('\0') {
        return Err(IdError::NotAName {
            kind: label,
            reason: "text with a null byte in it",
        });
    }
    Ok(())
}

/// Whether this text could name a contract or one of its checks.
///
/// Both are shown to the model and written into traces and reports beside other
/// text, so they are kept to a short token that cannot be mistaken for prose or
/// break a line.
fn a_contract_label_could_be_called_this(raw: &str, label: &'static str) -> Result<(), IdError> {
    if raw.len() > MAX_CONTRACT_ID_BYTES {
        return Err(IdError::TooLong {
            kind: label,
            limit: MAX_CONTRACT_ID_BYTES,
        });
    }
    if !raw
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
    {
        return Err(IdError::NotAName {
            kind: label,
            reason: "anything but letters, digits, and `.`, `_` or `-`",
        });
    }
    Ok(())
}

string_id!(
    /// Identity of a task contract.
    ContractId,
    "contract",
    a_contract_label_could_be_called_this
);

string_id!(
    /// Identity of one acceptance check within a task contract.
    CheckId,
    "check",
    a_contract_label_could_be_called_this
);

string_id!(
    /// Join key tying a user turn to the child work a manager owns.
    ///
    /// Metadata only: what the model is shown for a turn stays its text and its
    /// images, and this says nothing about either.
    WorkId,
    "work",
    a_join_key_could_be_called_this
);

string_id!(
    /// The id a client was told a user message goes by.
    ///
    /// ACP version 2 names every message, and a resumed session has to name a
    /// message it replays the way it named it when the message was accepted.
    /// Kept beside the turn for that, under the same rules as [`WorkId`]: it is
    /// stored with every turn that has one.
    MessageId,
    "message",
    a_join_key_could_be_called_this
);

/// Identity of one turn within a session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct TurnId(u64);

impl TurnId {
    /// Names a turn by its number.
    #[must_use]
    pub const fn new(id: u64) -> Self {
        Self(id)
    }

    /// The number.
    #[must_use]
    pub const fn get(self) -> u64 {
        self.0
    }
}

/// Identity of one tool call, as the transcript refers to it.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ToolLifecycleId {
    /// The turn the call belongs to.
    pub turn: TurnId,
    /// The call, as the provider named it.
    pub call: ToolCallId,
}

impl ToolLifecycleId {
    /// Names a call within a turn.
    #[must_use]
    pub fn new(turn: TurnId, call: ToolCallId) -> Self {
        Self { turn, call }
    }
}

#[cfg(test)]
mod tests;
