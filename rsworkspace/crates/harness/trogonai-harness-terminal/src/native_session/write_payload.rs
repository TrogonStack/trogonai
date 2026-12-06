//! Turning a [`WritePayload`] into the bytes a pty is actually written.

use crate::input::{NamedKey, WritePayload};

/// The bytes a named key sends, as an ANSI escape sequence where the key has
/// no literal character of its own.
pub(crate) const fn key_sequence(key: NamedKey) -> &'static str {
    match key {
        NamedKey::Enter => "\r",
        NamedKey::Tab => "\t",
        NamedKey::Escape => "\x1b",
        NamedKey::Backspace => "\x7f",
        NamedKey::Delete => "\x1b[3~",
        NamedKey::Insert => "\x1b[2~",
        NamedKey::ArrowUp => "\x1b[A",
        NamedKey::ArrowDown => "\x1b[B",
        NamedKey::ArrowLeft => "\x1b[D",
        NamedKey::ArrowRight => "\x1b[C",
        NamedKey::Home => "\x1b[H",
        NamedKey::End => "\x1b[F",
        NamedKey::PageUp => "\x1b[5~",
        NamedKey::PageDown => "\x1b[6~",
    }
}

/// The bytes to write to a pty for `payload`.
pub(crate) fn encode_write_payload(payload: &WritePayload) -> Vec<u8> {
    let mut result = Vec::new();
    match payload {
        WritePayload::Text(text) | WritePayload::Paste(text) => result.extend_from_slice(text.as_bytes()),
        WritePayload::Keys(keys) => {
            for key in keys {
                result.extend_from_slice(key_sequence(*key).as_bytes());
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
