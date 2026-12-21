//! Command output on its way to a model.
//!
//! Terminal control sequences are removed first, on the raw bytes, by
//! [`TerminalControlFilter`]: colors, cursor movement and lines a carriage
//! return redrew are what a terminal acts on, not what it leaves on the screen.
//! Nothing else is dropped. Every escape is longer than what it replaces, which
//! is why the byte budget beside it counts what was admitted rather than what
//! was written.

use std::fmt::Write as _;

use crate::terminal::utf8_sequence_len;
use crate::terminal_controls::TerminalControlFilter;

mod constants;
pub use constants::DIRECT_OUTPUT_LIMIT_BYTES;
use constants::WRITE_CANNOT_FAIL;

/// Projects command output for a model across the chunks it arrives in.
///
/// A reader draining a pipe cannot decide about a character whose bytes straddle
/// two reads. At most one unfinished character is held back, and
/// [`finish`](Self::finish) settles it: at that point the bytes are not
/// incomplete, they are invalid, and they are shown as the bytes they are.
/// Terminal control sequences are removed before escaping, so the current line
/// is also held back until a newline settles it; see [`TerminalControlFilter`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CommandOutputProjector {
    controls: TerminalControlFilter,
    pending: [u8; 3],
    pending_len: usize,
    escaped_controls: usize,
    escaped_invalid: usize,
}

impl CommandOutputProjector {
    /// Projects what can be decided and holds back what cannot.
    pub fn push(&mut self, raw: &[u8], out: &mut String) {
        let mut kept = Vec::with_capacity(raw.len());
        self.controls.push(raw, &mut kept);
        self.escape(&kept, out);
    }

    /// Escapes bytes the control filter kept, holding back an unfinished character.
    fn escape(&mut self, raw: &[u8], out: &mut String) {
        let mut combined = Vec::with_capacity(self.pending_len + raw.len());
        combined.extend_from_slice(&self.pending[..self.pending_len]);
        combined.extend_from_slice(raw);
        self.pending_len = 0;

        let mut index = 0;
        while index < combined.len() {
            let byte = combined[index];
            if byte < 0x80 {
                if byte == b'\n' {
                    out.push('\n');
                } else if byte < 0x20 || byte == 0x7f {
                    self.escaped_controls += 1;
                    write_byte_escape(out, byte);
                } else {
                    out.push(char::from(byte));
                }
                index += 1;
                continue;
            }

            let Some(sequence_len) = utf8_sequence_len(byte) else {
                self.escaped_invalid += 1;
                write_byte_escape(out, byte);
                index += 1;
                continue;
            };
            if combined.len() - index < sequence_len {
                let rest = &combined[index..];
                self.pending[..rest.len()].copy_from_slice(rest);
                self.pending_len = rest.len();
                break;
            }

            let sequence = &combined[index..index + sequence_len];
            let Ok(text) = std::str::from_utf8(sequence) else {
                self.escaped_invalid += 1;
                write_byte_escape(out, byte);
                index += 1;
                continue;
            };
            let scalar = text.chars().next().expect("a decoded sequence holds one character");
            if matches!(scalar as u32, 0x80..=0x9f) {
                self.escaped_controls += 1;
                write_c1_escape(out, scalar as u32);
            } else {
                out.push_str(text);
            }
            index += sequence_len;
        }
    }

    /// Projects whatever was held back, as the end of input makes it decidable.
    pub fn finish(&mut self, out: &mut String) {
        let mut kept = Vec::new();
        self.controls.finish(&mut kept);
        self.escape(&kept, out);
        for index in 0..self.pending_len {
            self.escaped_invalid += 1;
            write_byte_escape(out, self.pending[index]);
        }
        self.pending_len = 0;
    }

    /// How many control characters this projector has spelled out.
    #[must_use]
    pub const fn escaped_controls(&self) -> usize {
        self.escaped_controls
    }

    /// How many undecodable bytes this projector has spelled out.
    #[must_use]
    pub const fn escaped_invalid(&self) -> usize {
        self.escaped_invalid
    }
}

fn write_byte_escape(out: &mut String, byte: u8) {
    write!(out, "\\x{byte:02x}").expect(WRITE_CANNOT_FAIL);
}

fn write_c1_escape(out: &mut String, scalar: u32) {
    write!(out, "\\u{{{scalar:04x}}}").expect(WRITE_CANNOT_FAIL);
}

/// What charging a chunk against the budget settled.
///
/// Three outcomes are three outcomes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Charge {
    /// The whole chunk fit, and was counted.
    Admitted,
    /// This chunk is the one that overran the budget, and this caller is the
    /// single one that gets to say so.
    Tripped,
    /// The budget had already been overrun before this chunk arrived.
    Refused,
}

/// One command's output allowance, charged a whole chunk at a time.
///
/// A chunk is admitted whole or not at all, so the projected output never ends
/// mid-character because a limit landed inside one. Once the budget trips it
/// stays tripped: the command is being torn down, and later chunks from streams
/// that have not noticed yet are refused rather than partly kept.
///
/// Here the type is a plain value and the sharing is the caller's to declare, which is the only
/// way a Rust caller can be given a budget that is not shared at all.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OutputBudget {
    limit: usize,
    admitted: usize,
    tripped: bool,
}

impl OutputBudget {
    /// A budget that will admit `limit` bytes in total.
    #[must_use]
    pub const fn new(limit: usize) -> Self {
        Self {
            limit,
            admitted: 0,
            tripped: false,
        }
    }

    /// Charges one observed chunk.
    pub const fn charge(&mut self, observed_len: usize) -> Charge {
        if self.tripped {
            return Charge::Refused;
        }
        if observed_len <= self.limit - self.admitted {
            self.admitted += observed_len;
            return Charge::Admitted;
        }
        self.tripped = true;
        Charge::Tripped
    }

    /// How much of the allowance is left.
    #[must_use]
    pub const fn remaining(&self) -> usize {
        self.limit - self.admitted
    }

    /// How much has been admitted so far.
    #[must_use]
    pub const fn admitted(&self) -> usize {
        self.admitted
    }

    /// Whether the budget has been overrun.
    #[must_use]
    pub const fn tripped(&self) -> bool {
        self.tripped
    }
}

#[cfg(test)]
mod tests;
