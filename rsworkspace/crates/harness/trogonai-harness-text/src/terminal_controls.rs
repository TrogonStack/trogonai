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

const ESC: u8 = 0x1b;
const BEL: u8 = 0x07;

/// The longest control sequence (CSI or two-byte escape) recognized as one.
///
/// Real sequences are a handful of bytes. A longer run is not a sequence a
/// terminal would act on, and is shown rather than silently dropped.
const MAX_SEQUENCE_BYTES: usize = 64;

/// The longest control string (OSC, DCS, APC, PM, SOS) recognized as one.
///
/// A hyperlink's URL rides in an OSC string, so this is larger than
/// [`MAX_SEQUENCE_BYTES`]. Past it, a string introducer that never ended does
/// not get to swallow the rest of the output.
const MAX_CONTROL_STRING_BYTES: usize = 4096;

/// How much of an unfinished line is held back in case a carriage return
/// redraws it.
///
/// A redrawn progress line is cleared on every return and stays short. A line
/// longer than this is released so a reader is not kept waiting for its end.
const MAX_HELD_LINE_BYTES: usize = 4096;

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
mod tests {
    use super::*;

    fn stripped(chunks: &[&[u8]]) -> Vec<u8> {
        let mut filter = TerminalControlFilter::default();
        let mut out = Vec::new();
        for chunk in chunks {
            filter.push(chunk, &mut out);
        }
        filter.finish(&mut out);
        out
    }

    #[test]
    fn output_without_escapes_or_returns_is_borrowed_unchanged() {
        assert!(matches!(
            strip_terminal_controls(b"plain\ttext\n"),
            Cow::Borrowed(b"plain\ttext\n")
        ));
    }

    #[test]
    fn sgr_csi_osc_and_two_byte_sequences_are_removed_wherever_reads_split_them() {
        let raw: &[u8] = b"\x1b[1;32mok\x1b[0m \x1b]8;;https://example.test\x1b\\link\x1b]8;;\x1b\\ \
            \x1b]0;title\x07\x1b7\x1b8\x1b(B\x1bPq#0\x1b\\done\n";
        let whole = stripped(&[raw]);
        assert_eq!(whole, b"ok link done\n");
        for split in 0..raw.len() {
            assert_eq!(stripped(&[&raw[..split], &raw[split..]]), whole, "split at {split}");
        }
    }

    #[test]
    fn a_return_redraws_the_line_only_once_something_is_written_over_it() {
        assert_eq!(stripped(&[b"10%\r50%\r100%\n"]), b"100%\n");
        assert_eq!(
            stripped(&[b"kept\r\x1b[0m\n"]),
            b"kept\n",
            "resetting a color after the return writes nothing over the line"
        );
        assert_eq!(stripped(&[b"crlf\r\n"]), b"crlf\n");
        assert_eq!(stripped(&[b"tail\r"]), b"tail");
        assert_eq!(stripped(&[b"gone\r\x1b[K\n"]), b"\n");
        assert_eq!(stripped(&[b"gone\x1b[2Knew\n"]), b"new\n");
        assert_eq!(
            stripped(&[b"stays\x1b[K\n"]),
            b"stays\n",
            "erasing from the end of a line erases nothing"
        );
    }

    #[test]
    fn what_begins_no_sequence_is_passed_on_to_be_escaped() {
        assert_eq!(stripped(&[b"a\x1b\x01b"]), b"a\x1b\x01b");
        assert_eq!(stripped(&[b"a\x1b[31"]), b"a\x1b[31");
        assert_eq!(stripped(&[b"a\x1b[3\nb\n"]), b"a\x1b[3\nb\n");
        assert_eq!(stripped(&[b"a\x1b]0;no end\nb\n"]), b"a\x1b]0;no end\nb\n");
    }

    #[test]
    fn an_unterminated_string_cannot_swallow_the_output_after_it() {
        let mut raw = b"\x1b]".to_vec();
        raw.extend(std::iter::repeat_n(b'x', MAX_CONTROL_STRING_BYTES + 10));
        let out = stripped(&[&raw]);
        assert_eq!(out.len(), raw.len(), "every byte is shown");
        assert!(out.starts_with(b"\x1b]x"));
    }

    #[test]
    fn a_long_line_is_released_before_its_newline_arrives() {
        let mut filter = TerminalControlFilter::default();
        let mut out = Vec::new();
        filter.push(&vec![b'x'; MAX_HELD_LINE_BYTES], &mut out);
        assert_eq!(out.len(), MAX_HELD_LINE_BYTES);
        filter.push(b"short", &mut out);
        assert_eq!(out.len(), MAX_HELD_LINE_BYTES, "a short line waits for its end");
    }
}
