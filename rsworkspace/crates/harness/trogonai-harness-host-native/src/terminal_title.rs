//! Terminal-title escape sequences for the native host.
//!
//! The contract lives in `trogonai-harness-host`; this module writes the OSC sequence through this process's standard output.

use trogonai_harness_host::TerminalTitle;
use trogonai_harness_host::terminal_output::TerminalOutput;
use trogonai_harness_text::backward_boundary;
use trogonai_harness_types::ModelId;

use crate::terminal_output::NativeTerminalOutput;

mod constants;
pub use constants::{
    CLEAR_TITLE, TERMINAL_TITLE_DISPLAY_PREFIX, TERMINAL_TITLE_MAX_CONTENT_BYTES, TERMINAL_TITLE_MAX_LABEL_BYTES,
};
use constants::{TERMINAL_TITLE_OSC_PREFIX, TRUNCATION_MARKER};

/// Sets terminal titles through this process's standard output.
#[derive(Debug, Clone, Copy, Default)]
pub struct NativeTerminalTitle;

impl NativeTerminalTitle {
    /// Creates a native terminal-title writer.
    #[must_use]
    pub const fn new() -> Self {
        Self
    }
}

impl TerminalTitle for NativeTerminalTitle {
    fn set_model(&self, model: &ModelId) {
        let _ = set_terminal_title_label(model.as_str());
    }

    fn clear(&self) {
        let _ = NativeTerminalOutput::new().write_all(CLEAR_TITLE);
    }
}

/// Strips control characters and bounds a label before it reaches the terminal.
#[must_use]
#[expect(
    clippy::expect_used,
    reason = "only whole UTF-8 sequences are copied into the buffer, and it is cut on a character boundary"
)]
pub fn sanitized_terminal_title_label<'buf>(
    raw: &str,
    buffer: &'buf mut [u8; TERMINAL_TITLE_MAX_LABEL_BYTES],
) -> &'buf str {
    let raw_bytes = raw.as_bytes();
    let marker_bytes = TRUNCATION_MARKER.as_bytes();
    let mut source_index = 0;
    let mut written = 0;

    while source_index < raw_bytes.len() {
        let Some(sequence_len) = utf8_sequence_length(raw_bytes[source_index]) else {
            source_index += 1;
            continue;
        };
        if raw_bytes.len() - source_index < sequence_len {
            break;
        }
        let sequence = &raw_bytes[source_index..source_index + sequence_len];
        let Ok(text) = std::str::from_utf8(sequence) else {
            source_index += 1;
            continue;
        };
        let Some(codepoint) = text.chars().next().map(|ch| ch as u32) else {
            source_index += 1;
            continue;
        };
        source_index += sequence_len;

        if codepoint < 0x20 || (0x7f..=0x9f).contains(&codepoint) {
            continue;
        }
        if written + sequence_len > buffer.len() {
            let prefix = std::str::from_utf8(&buffer[..written]).expect("written label is utf-8");
            let truncate_at = backward_boundary(prefix, buffer.len() - marker_bytes.len());
            buffer[truncate_at..truncate_at + marker_bytes.len()].copy_from_slice(marker_bytes);
            written = truncate_at + marker_bytes.len();
            break;
        }
        buffer[written..written + sequence_len].copy_from_slice(sequence);
        written += sequence_len;
    }

    std::str::from_utf8(&buffer[..written]).expect("sanitized label is utf-8")
}

/// Writes one sanitized label to this process's standard output.
pub fn set_terminal_title_label(
    label: &str,
) -> Result<(), trogonai_harness_host::terminal_output::TerminalOutputError> {
    NativeTerminalOutput::new().write_all(&terminal_title_sequence(label))
}

/// Builds the OSC sequence for one label without touching the terminal.
#[must_use]
pub fn terminal_title_sequence(label: &str) -> Vec<u8> {
    let mut label_buffer = [0u8; TERMINAL_TITLE_MAX_LABEL_BYTES];
    let sanitized = sanitized_terminal_title_label(label, &mut label_buffer);
    let mut sequence = Vec::with_capacity(TERMINAL_TITLE_OSC_PREFIX.len() + TERMINAL_TITLE_MAX_CONTENT_BYTES + 1);
    sequence.extend_from_slice(TERMINAL_TITLE_OSC_PREFIX);
    sequence.extend_from_slice(TERMINAL_TITLE_DISPLAY_PREFIX.as_bytes());
    sequence.extend_from_slice(sanitized.as_bytes());
    sequence.push(0x07);
    sequence
}

fn utf8_sequence_length(first_byte: u8) -> Option<usize> {
    if first_byte < 0x80 {
        Some(1)
    } else if (first_byte & 0b1110_0000) == 0b1100_0000 {
        Some(2)
    } else if (first_byte & 0b1111_0000) == 0b1110_0000 {
        Some(3)
    } else if (first_byte & 0b1111_1000) == 0b1111_0000 {
        Some(4)
    } else {
        None
    }
}

#[cfg(test)]
mod tests;
