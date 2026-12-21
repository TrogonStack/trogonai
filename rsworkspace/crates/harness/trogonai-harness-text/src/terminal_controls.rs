//! Terminal control sequences, removed from command output before a model reads it.
//!
//! A command that believes it is talking to a terminal colors its words, moves
//! the cursor and redraws a progress line with carriage returns. A terminal
//! obeys those bytes and shows the final picture. A model is shown the bytes,
//! spelled out, so colored output costs more tokens than the text it colors
//! and reads as noise. This filter keeps what a terminal would have left on
//! the screen for line-oriented output: the text, without its colors, cursor
//! movement or title changes, and each redrawn line in its final state.
//!
//! It works on raw bytes, before any escaping. Once output has been escaped, a
//! real escape byte and a file that contains the four characters `\x1b` read
//! the same, and only the first may be removed.
//!
//! Only well-formed sequences are removed. An escape byte that begins no
//! sequence, or a sequence the output never finished, is passed on so that the
//! escaping after this filter spells it out: what cannot be recognized as a
//! terminal instruction is not hidden.

use std::borrow::Cow;

mod constants;
use constants::{BEL, ESC, MAX_CONTROL_STRING_BYTES, MAX_HELD_LINE_BYTES, MAX_SEQUENCE_BYTES};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum State {
    #[default]
    Ground,
    /// After an escape byte.
    Escape,
    /// After an escape byte and intermediate bytes, as in `ESC ( B`.
    Intermediate,
    /// Inside `ESC [`, before its final byte.
    Csi,
    /// Inside an OSC, DCS, APC, PM or SOS string, before its terminator.
    ControlString,
    /// After an escape byte inside a control string, which may be its terminator.
    ControlStringEscape,
}

/// Removes terminal control sequences from output that arrives in chunks.
///
/// A sequence can straddle two reads, and a carriage return can redraw a line
/// that began in an earlier one. The filter therefore holds back the bytes of
/// an unfinished sequence and of the current line, and hands over a line once
/// a newline ends it. [`finish`](Self::finish) settles what is still held.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TerminalControlFilter {
    state: State,
    /// The bytes of the sequence being read, shown if it turns out not to be one.
    held: Vec<u8>,
    /// The current line, which a carriage return may still redraw.
    line: Vec<u8>,
    /// A carriage return was read, and nothing has yet been written over the line.
    returned: bool,
}

impl TerminalControlFilter {
    /// Filters one chunk, appending to `out` every line that is now settled.
    pub fn push(&mut self, raw: &[u8], out: &mut Vec<u8>) {
        for &byte in raw {
            self.consume(byte, out);
        }
    }

    /// Appends whatever is still held, as the end of the output settles it.
    ///
    /// A sequence that never finished is passed on as the bytes it was. A
    /// trailing carriage return redraws nothing, so the line it ended stays.
    pub fn finish(&mut self, out: &mut Vec<u8>) {
        if self.state != State::Ground {
            self.abandon_sequence(out);
        }
        self.returned = false;
        out.append(&mut self.line);
    }

    fn consume(&mut self, byte: u8, out: &mut Vec<u8>) {
        match self.state {
            State::Ground => self.ground(byte, out),
            State::Escape => match byte {
                b'[' => self.enter(State::Csi, byte),
                b']' | b'P' | b'X' | b'^' | b'_' => self.enter(State::ControlString, byte),
                0x20..=0x2f => self.enter(State::Intermediate, byte),
                0x30..=0x7e => self.complete(),
                _ => self.interrupt(byte, out),
            },
            State::Intermediate => match byte {
                0x20..=0x2f if self.held.len() < MAX_SEQUENCE_BYTES => self.held.push(byte),
                0x30..=0x7e => self.complete(),
                _ => self.interrupt(byte, out),
            },
            State::Csi => match byte {
                0x20..=0x3f if self.held.len() < MAX_SEQUENCE_BYTES => self.held.push(byte),
                0x40..=0x7e => {
                    if byte == b'K' {
                        self.erase_in_line();
                    }
                    self.complete();
                }
                _ => self.interrupt(byte, out),
            },
            State::ControlString => match byte {
                BEL => self.complete(),
                ESC => self.enter(State::ControlStringEscape, byte),
                // No terminal instruction spans lines, so a newline means the
                // introducer was not one.
                b'\n' => self.interrupt(byte, out),
                _ if self.held.len() < MAX_CONTROL_STRING_BYTES => self.held.push(byte),
                _ => self.interrupt(byte, out),
            },
            State::ControlStringEscape => {
                if byte == b'\\' {
                    self.complete();
                } else {
                    // The escape ended the string and begins a sequence of its own.
                    self.complete();
                    self.start_escape();
                    self.consume(byte, out);
                }
            }
        }
    }

    fn ground(&mut self, byte: u8, out: &mut Vec<u8>) {
        match byte {
            ESC => self.start_escape(),
            b'\r' => self.returned = true,
            b'\n' => {
                self.returned = false;
                self.line.push(byte);
                out.append(&mut self.line);
            }
            _ => self.write(byte, out),
        }
    }

    /// Writes one byte onto the current line, over it if a return came first.
    fn write(&mut self, byte: u8, out: &mut Vec<u8>) {
        if self.returned {
            self.returned = false;
            self.line.clear();
        }
        self.line.push(byte);
        if self.line.len() >= MAX_HELD_LINE_BYTES {
            out.append(&mut self.line);
        }
    }

    fn start_escape(&mut self) {
        self.state = State::Escape;
        self.held.clear();
        self.held.push(ESC);
    }

    fn enter(&mut self, state: State, byte: u8) {
        self.state = state;
        self.held.push(byte);
    }

    fn complete(&mut self) {
        self.state = State::Ground;
        self.held.clear();
    }

    /// `ESC [ K` erases from the cursor. The cursor is at the end of the line
    /// unless a return moved it to the start, and `1K` and `2K` reach the start
    /// wherever it is.
    fn erase_in_line(&mut self) {
        let parameter = &self.held[2..];
        if self.returned || parameter == b"1" || parameter == b"2" {
            self.line.clear();
        }
    }

    /// A byte that cannot continue the sequence: the sequence is shown as the
    /// bytes it was, and the byte is read afresh.
    fn interrupt(&mut self, byte: u8, out: &mut Vec<u8>) {
        self.abandon_sequence(out);
        self.consume(byte, out);
    }

    fn abandon_sequence(&mut self, out: &mut Vec<u8>) {
        self.state = State::Ground;
        let held = std::mem::take(&mut self.held);
        for &byte in &held {
            self.write(byte, out);
        }
        self.held = held;
        self.held.clear();
    }
}

/// Removes terminal control sequences from complete output.
///
/// Output with no escape byte and no carriage return is returned as it is.
#[must_use]
pub fn strip_terminal_controls(raw: &[u8]) -> Cow<'_, [u8]> {
    if !raw.iter().any(|byte| matches!(*byte, ESC | b'\r')) {
        return Cow::Borrowed(raw);
    }
    let mut filter = TerminalControlFilter::default();
    let mut out = Vec::with_capacity(raw.len());
    filter.push(raw, &mut out);
    filter.finish(&mut out);
    Cow::Owned(out)
}

#[cfg(test)]
mod tests;
