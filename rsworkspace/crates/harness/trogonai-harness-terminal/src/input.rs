//! What may be sent to a terminal session.

use serde::{Deserialize, Serialize};

use crate::limits::{MAX_WRITE_BYTES, MAX_WRITE_ITEMS};

/// A key with a name rather than a character.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NamedKey {
    /// Enter.
    Enter,
    /// Tab.
    Tab,
    /// Escape.
    Escape,
    /// Backspace.
    Backspace,
    /// Delete.
    Delete,
    /// Insert.
    Insert,
    /// The up arrow.
    ArrowUp,
    /// The down arrow.
    ArrowDown,
    /// The left arrow.
    ArrowLeft,
    /// The right arrow.
    ArrowRight,
    /// Home.
    Home,
    /// End.
    End,
    /// Page up.
    PageUp,
    /// Page down.
    PageDown,
}

/// A character that is not a control character.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, thiserror::Error)]
#[error("only a letter, an `@` through `_`, or a `?` names a control character")]
pub struct InvalidControlInputError;

/// The name [`InvalidControlInputError`] had before every error type ended in `Error`.
pub type InvalidControlInput = InvalidControlInputError;

/// A control character, named by the key held with control.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "ControlInputWire", into = "ControlInputWire")]
pub struct ControlInput(u8);

impl ControlInput {
    /// Ctrl-C, which interrupts the foreground program.
    pub const CTRL_C: Self = Self(b'c');
    /// Ctrl-D, which ends the input a program reads.
    pub const CTRL_D: Self = Self(b'd');

    /// The control character `character` names.
    ///
    /// # Errors
    ///
    /// [`InvalidControlInputError`] when the character names none: control takes
    /// `@` through `_`, a lowercase letter, or `?`.
    pub const fn new(character: u8) -> Result<Self, InvalidControlInputError> {
        let uppercase = character >= b'@' && character <= b'_';
        let lowercase = character >= b'a' && character <= b'z';
        if uppercase || lowercase || character == b'?' {
            Ok(Self(character))
        } else {
            Err(InvalidControlInputError)
        }
    }

    /// The character control is held with.
    #[must_use]
    pub const fn character(self) -> u8 {
        self.0
    }
}

/// Nothing to send, or more than one write's worth.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, thiserror::Error)]
#[error("a write carries something, and no more than one write's worth of it")]
pub struct InvalidWritePayloadError;

/// The name [`InvalidWritePayloadError`] had before every error type ended in `Error`.
pub type InvalidWritePayload = InvalidWritePayloadError;

/// What one write carries.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "WritePayloadWire", into = "WritePayloadWire")]
pub enum WritePayload {
    /// Bytes, as if typed.
    Text(String),
    /// Named keys.
    Keys(Vec<NamedKey>),
    /// Control characters.
    Controls(Vec<ControlInput>),
    /// Bytes, as if pasted.
    Paste(String),
}

impl WritePayload {
    /// Bytes, as if typed.
    ///
    /// # Errors
    ///
    /// [`InvalidWritePayloadError`] when there is nothing to send or more than
    /// [`MAX_WRITE_BYTES`] of it.
    pub fn text(bytes: impl Into<String>) -> Result<Self, InvalidWritePayloadError> {
        Ok(Self::Text(bounded_bytes(bytes.into())?))
    }

    /// Bytes, as if pasted.
    ///
    /// # Errors
    ///
    /// [`InvalidWritePayloadError`] when there is nothing to send or more than
    /// [`MAX_WRITE_BYTES`] of it.
    pub fn paste(bytes: impl Into<String>) -> Result<Self, InvalidWritePayloadError> {
        Ok(Self::Paste(bounded_bytes(bytes.into())?))
    }

    /// Named keys.
    ///
    /// # Errors
    ///
    /// [`InvalidWritePayloadError`] when there are none or more than
    /// [`MAX_WRITE_ITEMS`] of them.
    pub fn keys(keys: Vec<NamedKey>) -> Result<Self, InvalidWritePayloadError> {
        Ok(Self::Keys(bounded_items(keys)?))
    }

    /// Control characters.
    ///
    /// # Errors
    ///
    /// [`InvalidWritePayloadError`] when there are none or more than
    /// [`MAX_WRITE_ITEMS`] of them.
    pub fn controls(controls: Vec<ControlInput>) -> Result<Self, InvalidWritePayloadError> {
        Ok(Self::Controls(bounded_items(controls)?))
    }
}

/// A control character as it is written down, which is a byte and no promise.
#[derive(Serialize, Deserialize)]
struct ControlInputWire {
    character: u8,
}

impl TryFrom<ControlInputWire> for ControlInput {
    type Error = InvalidControlInputError;

    fn try_from(wire: ControlInputWire) -> Result<Self, Self::Error> {
        Self::new(wire.character)
    }
}

impl From<ControlInput> for ControlInputWire {
    fn from(input: ControlInput) -> Self {
        Self {
            character: input.character(),
        }
    }
}

/// What one write carries, as it is written down, which is bytes or items and
/// no promise about how many.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum WritePayloadWire {
    Text(String),
    Keys(Vec<NamedKey>),
    Controls(Vec<ControlInput>),
    Paste(String),
}

impl TryFrom<WritePayloadWire> for WritePayload {
    type Error = InvalidWritePayloadError;

    fn try_from(wire: WritePayloadWire) -> Result<Self, Self::Error> {
        match wire {
            WritePayloadWire::Text(bytes) => Self::text(bytes),
            WritePayloadWire::Keys(keys) => Self::keys(keys),
            WritePayloadWire::Controls(controls) => Self::controls(controls),
            WritePayloadWire::Paste(bytes) => Self::paste(bytes),
        }
    }
}

impl From<WritePayload> for WritePayloadWire {
    fn from(payload: WritePayload) -> Self {
        match payload {
            WritePayload::Text(bytes) => Self::Text(bytes),
            WritePayload::Keys(keys) => Self::Keys(keys),
            WritePayload::Controls(controls) => Self::Controls(controls),
            WritePayload::Paste(bytes) => Self::Paste(bytes),
        }
    }
}

fn bounded_bytes(bytes: String) -> Result<String, InvalidWritePayloadError> {
    if bytes.is_empty() || bytes.len() > MAX_WRITE_BYTES {
        Err(InvalidWritePayloadError)
    } else {
        Ok(bytes)
    }
}

fn bounded_items<T>(items: Vec<T>) -> Result<Vec<T>, InvalidWritePayloadError> {
    if items.is_empty() || items.len() > MAX_WRITE_ITEMS {
        Err(InvalidWritePayloadError)
    } else {
        Ok(items)
    }
}

/// A signal that may be sent to a terminal session's child.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Signal {
    /// Hang up.
    Hangup,
    /// Interrupt, as control-C does.
    Interrupt,
    /// Quit.
    Quit,
    /// Terminate.
    Terminate,
    /// Kill, which cannot be caught.
    Kill,
}

impl Signal {
    /// The name this signal is written under.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Hangup => "hangup",
            Self::Interrupt => "interrupt",
            Self::Quit => "quit",
            Self::Terminate => "terminate",
            Self::Kill => "kill",
        }
    }
}

/// How a terminal session is closed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClosePolicy {
    /// Ask the child to end, and wait for it.
    Graceful,
    /// End it.
    Force,
}

impl ClosePolicy {
    /// The name this policy is written under.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Graceful => "graceful",
            Self::Force => "force",
        }
    }
}

impl NamedKey {
    /// The name this key is written under.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Enter => "enter",
            Self::Tab => "tab",
            Self::Escape => "escape",
            Self::Backspace => "backspace",
            Self::Delete => "delete",
            Self::Insert => "insert",
            Self::ArrowUp => "arrow_up",
            Self::ArrowDown => "arrow_down",
            Self::ArrowLeft => "arrow_left",
            Self::ArrowRight => "arrow_right",
            Self::Home => "home",
            Self::End => "end",
            Self::PageUp => "page_up",
            Self::PageDown => "page_down",
        }
    }
}

#[cfg(test)]
mod tests;
