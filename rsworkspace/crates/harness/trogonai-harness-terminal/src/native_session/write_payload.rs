//! Turning a [`WritePayload`] into the bytes a pty is actually written.

use crate::input::{NamedKey, WritePayload};

/// What the arrows, Home and End send, which the program in the terminal chooses (DECCKM).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CursorKeyMode {
    /// `CSI` sequences, what a terminal starts with.
    Normal,
    /// `SS3` sequences, what a full-screen program usually asks for.
    Application,
}

impl CursorKeyMode {
    /// The mode a terminal is in when its application cursor keys are `enabled`.
    pub(crate) const fn from_application(enabled: bool) -> Self {
        if enabled { Self::Application } else { Self::Normal }
    }
}

/// Whether the bytes of `payload` depend on the [`CursorKeyMode`].
pub(crate) fn follows_cursor_key_mode(payload: &WritePayload) -> bool {
    let WritePayload::Keys(keys) = payload else {
        return false;
    };
    keys.iter()
        .any(|key| key_sequence(*key, CursorKeyMode::Normal) != key_sequence(*key, CursorKeyMode::Application))
}

/// The bytes a named key sends, as an ANSI escape sequence where the key has
/// no literal character of its own.
pub(crate) const fn key_sequence(key: NamedKey, cursor_keys: CursorKeyMode) -> &'static str {
    match (key, cursor_keys) {
        (NamedKey::Enter, _) => "\r",
        (NamedKey::Tab, _) => "\t",
        (NamedKey::Escape, _) => "\x1b",
        (NamedKey::Backspace, _) => "\x7f",
        (NamedKey::Delete, _) => "\x1b[3~",
        (NamedKey::Insert, _) => "\x1b[2~",
        (NamedKey::ArrowUp, CursorKeyMode::Normal) => "\x1b[A",
        (NamedKey::ArrowUp, CursorKeyMode::Application) => "\x1bOA",
        (NamedKey::ArrowDown, CursorKeyMode::Normal) => "\x1b[B",
        (NamedKey::ArrowDown, CursorKeyMode::Application) => "\x1bOB",
        (NamedKey::ArrowLeft, CursorKeyMode::Normal) => "\x1b[D",
        (NamedKey::ArrowLeft, CursorKeyMode::Application) => "\x1bOD",
        (NamedKey::ArrowRight, CursorKeyMode::Normal) => "\x1b[C",
        (NamedKey::ArrowRight, CursorKeyMode::Application) => "\x1bOC",
        (NamedKey::Home, CursorKeyMode::Normal) => "\x1b[H",
        (NamedKey::Home, CursorKeyMode::Application) => "\x1bOH",
        (NamedKey::End, CursorKeyMode::Normal) => "\x1b[F",
        (NamedKey::End, CursorKeyMode::Application) => "\x1bOF",
        (NamedKey::PageUp, _) => "\x1b[5~",
        (NamedKey::PageDown, _) => "\x1b[6~",
    }
}

/// The bytes to write to a pty in `cursor_keys` mode for `payload`.
pub(crate) fn encode_write_payload(payload: &WritePayload, cursor_keys: CursorKeyMode) -> Vec<u8> {
    let mut result = Vec::new();
    match payload {
        WritePayload::Text(text) | WritePayload::Paste(text) => result.extend_from_slice(text.as_bytes()),
        WritePayload::Keys(keys) => {
            for key in keys {
                result.extend_from_slice(key_sequence(*key, cursor_keys).as_bytes());
            }
        }
        WritePayload::Controls(controls) => {
            for control in controls {
                let character = control.character();
                let byte = if character == b'?' {
                    0x7f
                } else {
                    character.to_ascii_uppercase() & 0x1f
                };
                result.push(byte);
            }
        }
    }
    result
}

#[cfg(test)]
mod tests;
