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

const WRITE_CANNOT_FAIL: &str = "writing to a string cannot fail";

/// The most output one directly executed command may return.
pub const DIRECT_OUTPUT_LIMIT_BYTES: usize = 65_536;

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
mod tests {
    use super::*;

    fn projected(chunks: &[&[u8]]) -> String {
        let mut projector = CommandOutputProjector::default();
        let mut out = String::new();
        for chunk in chunks {
            projector.push(chunk, &mut out);
        }
        projector.finish(&mut out);
        out
    }

    #[test]
    fn controls_invalid_bytes_and_split_characters_are_all_made_visible() {
        assert_eq!(
            projected(&[
                b"ok\n\x00\x07\x08\x09\x1b\x7f",
                b"\xc2",
                b"\x85",
                b"\xe2\x82",
                b"\xac",
                b"\xff\xf0\x9f",
            ]),
            "ok\n\\x00\\x07\\x08\\x09\\x1b\\x7f\\u{0085}\u{20ac}\\xff\\xf0\\x9f"
        );
    }

    #[test]
    fn every_c0_byte_and_del_is_escaped_and_ordinary_text_is_not() {
        let mut raw: Vec<u8> = (0u8..0x20).collect();
        raw.push(0x7f);
        raw.extend_from_slice("ASCII \u{00e9} \u{1f642}\n".as_bytes());

        let out = projected(&[&raw]);
        assert!(out.contains("\\x00"));
        assert!(out.contains("\\x1f"));
        assert!(out.contains("\\x7f"));
        assert!(out.contains("ASCII \u{00e9} \u{1f642}\n"));
        assert!(
            out.len() <= raw.len() * 4,
            "an escape is four bytes at most, so projection cannot exceed four times its input"
        );
    }

    #[test]
    fn a_newline_is_the_one_control_byte_that_survives() {
        assert_eq!(projected(&[b"a\nb"]), "a\nb");
        assert_eq!(
            projected(&[b"a\rb"]),
            "b",
            "a carriage return redraws its line rather than surviving"
        );
        assert_eq!(projected(&[b"a\tb"]), "a\\x09b");
    }

    #[test]
    fn colors_and_cursor_moves_never_reach_the_model() {
        assert_eq!(
            projected(&[
                b"\x1b[1m\x1b[32m   Compiling\x1b[0m demo v0.1.0\n",
                b"\x1b[2K\x1b[1A\x1b[?25l\x1b(Bwarning\x1b[0m: unused\n",
            ]),
            "   Compiling demo v0.1.0\nwarning: unused\n"
        );
    }

    #[test]
    fn a_line_redrawn_with_carriage_returns_keeps_only_its_final_state() {
        assert_eq!(
            projected(&[
                b"Building [>  ] 1/3\rBuilding [=> ] 2/3\r",
                b"Building [==>] 3/3\nnext\n"
            ]),
            "Building [==>] 3/3\nnext\n"
        );
        assert_eq!(projected(&[b"one\r\ntwo\r", b"\n"]), "one\ntwo\n");
        assert_eq!(
            projected(&[b"50%\r\x1b[K"]),
            "",
            "a line cleared after its return is gone"
        );
    }

    #[test]
    fn an_escape_sequence_split_across_reads_is_still_removed() {
        assert_eq!(
            projected(&[
                b"ok \x1b",
                b"[3",
                b"1mred\x1b[0m \x1b]8;;https://example.test\x1b",
                b"\\link\x1b]8;;\x07 \x1b]0;title\x07done\n",
            ]),
            "ok red link done\n"
        );
    }

    #[test]
    fn controls_that_begin_no_sequence_are_still_spelled_out() {
        assert_eq!(projected(&[b"\x07bell\x1b\x01\t"]), "\\x07bell\\x1b\\x01\\x09");
        assert_eq!(
            projected(&[b"cut \x1b[31"]),
            "cut \\x1b[31",
            "a sequence the output never finished is shown, not swallowed"
        );
        assert_eq!(
            projected(&[b"a \x1b[3\nb\n"]),
            "a \\x1b[3\nb\n",
            "a newline ends a broken sequence and survives as a newline"
        );
    }

    #[test]
    fn text_that_spells_an_escape_is_left_as_the_text_it_is() {
        assert_eq!(projected(&[b"printf '\\x1b[31m' \\r\n"]), "printf '\\x1b[31m' \\r\n");
    }

    #[test]
    fn a_character_that_never_arrives_is_shown_as_the_bytes_it_was() {
        assert_eq!(projected(&[b"a\xe2\x82"]), "a\\xe2\\x82");
    }

    #[test]
    fn an_overlong_encoding_is_refused_one_byte_at_a_time() {
        assert_eq!(projected(&[b"\xc0\xaf"]), "\\xc0\\xaf");
    }

    #[test]
    fn the_projector_counts_what_it_had_to_escape() {
        let mut projector = CommandOutputProjector::default();
        let mut out = String::new();
        projector.push(b"\x07ok\n\xff", &mut out);
        projector.push(b"\xc2\x85", &mut out);
        projector.push(b"\xe2", &mut out);
        projector.finish(&mut out);

        assert_eq!(projector.escaped_controls(), 2, "the bell and the C1 byte");
        assert_eq!(
            projector.escaped_invalid(),
            2,
            "the stray 0xff, and the lead byte nothing followed"
        );
    }

    #[test]
    fn bidirectional_overrides_reach_the_model_unescaped() {
        assert_eq!(
            projected(&["a\u{202e}b".as_bytes()]),
            "a\u{202e}b",
            "this boundary answers for a model, not for a terminal; \
             crate::terminal is what a terminal is shown"
        );
    }

    #[test]
    fn a_budget_admits_whole_chunks_and_trips_exactly_once() {
        let mut budget = OutputBudget::new(8);
        assert_eq!(budget.charge(4), Charge::Admitted);
        assert_eq!(budget.remaining(), 4);
        assert_eq!(budget.charge(4), Charge::Admitted);
        assert_eq!(budget.remaining(), 0);
        assert_eq!(budget.charge(1), Charge::Tripped);
        assert_eq!(budget.charge(1), Charge::Refused);
        assert_eq!(budget.admitted(), 8);
        assert!(budget.tripped());
    }

    #[test]
    fn a_chunk_that_would_overrun_is_refused_whole_rather_than_clipped() {
        let mut budget = OutputBudget::new(8);
        assert_eq!(budget.charge(9), Charge::Tripped);
        assert_eq!(
            budget.admitted(),
            0,
            "nothing of the chunk was kept, so nothing of it was charged"
        );
    }

    #[test]
    fn one_of_many_concurrent_producers_owns_the_trip() {
        use std::sync::Mutex;
        use std::sync::atomic::{AtomicUsize, Ordering};

        let budget = Mutex::new(OutputBudget::new(16));
        let owners = AtomicUsize::new(0);

        std::thread::scope(|scope| {
            for _ in 0..32 {
                scope.spawn(|| {
                    let charge = budget.lock().expect("the budget is not poisoned").charge(1);
                    if charge == Charge::Tripped {
                        owners.fetch_add(1, Ordering::SeqCst);
                    }
                });
            }
        });

        let budget = budget.into_inner().expect("the budget is not poisoned");
        assert_eq!(budget.admitted(), 16);
        assert!(budget.tripped());
        assert_eq!(owners.load(Ordering::SeqCst), 1);
    }
}
