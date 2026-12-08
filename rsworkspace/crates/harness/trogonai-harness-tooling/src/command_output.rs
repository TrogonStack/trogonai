//! Canonical projection of raw command output.
//!
//! A running command emits bytes in arbitrary chunks: a UTF-8 scalar or an ANSI
//! escape can straddle two callbacks, and a bare carriage return rewrites the
//! line already delivered. [`Decoder`] absorbs that and reports presentation-safe
//! record operations, so the same command produces the same records no matter
//! how the operating system split its writes.
//!
//! [`CanonicalOutput`] collects those operations into records, and
//! [`canonicalize_foreground_result`] reverses the finished-result envelope back
//! into the same shape, so a replayed result can be compared against what was
//! seen live.

use std::str;

mod constants;
pub use constants::MAX_FOREGROUND_RESULT_ENVELOPE_BYTES;
use constants::{ASCII_ESCAPE, ESCAPE_CAPACITY, PLAIN_TEXT_BATCH_BYTES};

/// Which of a command's two output streams a record came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Stream {
    /// The command's standard output.
    Stdout,
    /// The command's standard error.
    Stderr,
}

impl Stream {
    const ALL: [Self; 2] = [Self::Stdout, Self::Stderr];

    /// The stable slot this stream occupies in per-stream decoder state.
    #[must_use]
    pub const fn index(self) -> usize {
        match self {
            Self::Stdout => 0,
            Self::Stderr => 1,
        }
    }

    /// The name this stream carries in the finished-result envelope.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Stdout => "stdout",
            Self::Stderr => "stderr",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum EscapeState {
    #[default]
    None,
    Escape,
    Csi,
    Osc,
    OscEscape,
}

/// Why a byte of the raw stream is not present verbatim in the visible text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransformKind {
    /// The byte was projected as a `\xHH` escape.
    ByteEscape,
    /// The byte was part of a C1 control scalar projected as `\u{00HH}`.
    C1Escape,
    /// The byte belonged to an ANSI escape sequence that was removed.
    EscapeByte,
    /// A carriage return without a following newline rewrote the line.
    BareCr,
}

/// One raw byte that did not survive into the visible text unchanged.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TransformEvent {
    /// Byte offset into the record's visible text where the byte would have sat.
    pub visible_offset: usize,
    /// Why the byte is missing.
    pub kind: TransformKind,
    /// The raw byte itself.
    pub byte: u8,
}

/// Receives the record operations a [`Decoder`] derives from raw bytes.
pub trait DecoderSink {
    /// Appends visible text to the open record.
    fn append_text(&mut self, text: &str);

    /// Appends a nonempty run of tabs or printable ASCII with no pending decoder state.
    ///
    /// The default preserves individual scalar callbacks. Sinks may batch this
    /// run only when record ownership, retention and interruption stay equivalent.
    fn append_plain_text(&mut self, text: &str) {
        let mut scalar = [0; 4];
        for character in text.chars() {
            self.append_text(character.encode_utf8(&mut scalar));
        }
    }

    /// Notes a raw byte that the visible text does not carry verbatim.
    fn record_transform(&mut self, kind: TransformKind, byte: u8) {
        let _ = (kind, byte);
    }

    /// Terminates the open record; the next text starts a new one.
    fn finish_line(&mut self);

    /// Discards what the open record holds so far, keeping its identity.
    fn replace_line(&mut self);
}

/// Incrementally converts raw command bytes into presentation-safe logical
/// record operations. The caller owns record storage and line identity.
#[derive(Debug, Clone)]
pub struct Decoder {
    utf8_pending: [u8; 4],
    utf8_pending_len: usize,
    pending_cr: bool,
    escape_state: EscapeState,
    escape_bytes: [u8; ESCAPE_CAPACITY],
    escape_len: usize,
    escape_overflow: bool,
}

impl Default for Decoder {
    fn default() -> Self {
        Self {
            utf8_pending: [0; 4],
            utf8_pending_len: 0,
            pending_cr: false,
            escape_state: EscapeState::None,
            escape_bytes: [0; ESCAPE_CAPACITY],
            escape_len: 0,
            escape_overflow: false,
        }
    }
}

impl Decoder {
    /// Feeds one chunk of raw bytes, in the order the command produced them.
    #[expect(clippy::expect_used, reason = "plain command output is ASCII")]
    pub fn append<S: DecoderSink + ?Sized>(&mut self, raw: &[u8], sink: &mut S) {
        let mut offset = 0;
        while offset < raw.len() {
            if self.is_idle() {
                let window = &raw[offset..raw.len().min(offset + PLAIN_TEXT_BATCH_BYTES)];
                let count = window
                    .iter()
                    .position(|byte| !matches!(byte, b'\t' | 0x20..=0x7e))
                    .unwrap_or(window.len());
                if count > 0 {
                    sink.append_plain_text(str::from_utf8(&window[..count]).expect("plain command output is ASCII"));
                    offset += count;
                    continue;
                }
            }
            self.consume_byte(raw[offset], sink);
            offset += 1;
        }
    }

    /// Flushes everything held back waiting for more bytes.
    pub fn finish<S: DecoderSink + ?Sized>(&mut self, sink: &mut S) {
        self.pending_cr = false;
        self.flush_utf8(sink, true);
        if self.escape_state != EscapeState::None {
            self.flush_incomplete_escape(sink);
        }
    }

    /// Returns true when the next callback has no dependency on prior bytes.
    #[must_use]
    pub const fn is_idle(&self) -> bool {
        self.utf8_pending_len == 0 && !self.pending_cr && matches!(self.escape_state, EscapeState::None)
    }

    fn consume_byte<S: DecoderSink + ?Sized>(&mut self, byte: u8, sink: &mut S) {
        if self.escape_state != EscapeState::None && self.consume_escape_byte(byte, sink) {
            return;
        }

        if self.pending_cr {
            self.pending_cr = false;
            if byte == b'\n' {
                self.flush_utf8(sink, true);
                sink.finish_line();
                return;
            }
            sink.replace_line();
            sink.record_transform(TransformKind::BareCr, b'\r');
        }

        if byte == 0x1b {
            self.flush_utf8(sink, true);
            sink.record_transform(TransformKind::EscapeByte, byte);
            self.start_escape();
            return;
        }
        if byte == b'\r' {
            self.flush_utf8(sink, true);
            self.pending_cr = true;
            return;
        }
        if byte == b'\n' {
            self.flush_utf8(sink, true);
            sink.finish_line();
            return;
        }
        if byte >= 0x80 {
            self.append_utf8_byte(byte, sink);
            return;
        }

        self.flush_utf8(sink, true);
        if byte == b'\t' || (0x20..0x7f).contains(&byte) {
            append_byte(sink, byte);
            return;
        }
        emit_escaped_byte(sink, TransformKind::ByteEscape, byte);
    }

    fn append_utf8_byte<S: DecoderSink + ?Sized>(&mut self, byte: u8, sink: &mut S) {
        if self.utf8_pending_len == self.utf8_pending.len() {
            emit_escaped_byte(sink, TransformKind::ByteEscape, self.utf8_pending[0]);
            self.shift_utf8_pending(1);
        }
        self.utf8_pending[self.utf8_pending_len] = byte;
        self.utf8_pending_len += 1;
        self.flush_utf8(sink, false);
    }

    #[expect(clippy::expect_used, reason = "escapes are built from ASCII; a validated scalar")]
    fn flush_utf8<S: DecoderSink + ?Sized>(&mut self, sink: &mut S, final_flush: bool) {
        while self.utf8_pending_len > 0 {
            let pending = self.utf8_pending;
            let sequence_len = utf8_sequence_length(pending[0]).unwrap_or(1);
            if sequence_len == 1 {
                emit_escaped_byte(sink, TransformKind::ByteEscape, pending[0]);
                self.shift_utf8_pending(1);
                continue;
            }
            if self.utf8_pending_len < sequence_len {
                if !final_flush {
                    return;
                }
                emit_escaped_byte(sink, TransformKind::ByteEscape, pending[0]);
                self.shift_utf8_pending(1);
                continue;
            }

            let sequence = &pending[..sequence_len];
            let Some(scalar) = str::from_utf8(sequence).ok().and_then(|text| text.chars().next()) else {
                emit_escaped_byte(sink, TransformKind::ByteEscape, pending[0]);
                self.shift_utf8_pending(1);
                continue;
            };
            if ('\u{80}'..='\u{9f}').contains(&scalar) {
                for byte in sequence {
                    sink.record_transform(TransformKind::C1Escape, *byte);
                }
                let value = scalar as u8;
                let escaped = [
                    b'\\',
                    b'u',
                    b'{',
                    b'0',
                    b'0',
                    hex_digit(value >> 4),
                    hex_digit(value & 0x0f),
                    b'}',
                ];
                sink.append_text(str::from_utf8(&escaped).expect(ASCII_ESCAPE));
            } else {
                sink.append_text(str::from_utf8(sequence).expect("a validated scalar"));
            }
            self.shift_utf8_pending(sequence_len);
        }
    }

    fn shift_utf8_pending(&mut self, count: usize) {
        self.utf8_pending.copy_within(count..self.utf8_pending_len, 0);
        self.utf8_pending_len -= count;
    }

    fn start_escape(&mut self) {
        self.escape_state = EscapeState::Escape;
        self.escape_len = 0;
        self.escape_overflow = false;
        self.record_escape_byte(0x1b);
    }

    fn consume_escape_byte<S: DecoderSink + ?Sized>(&mut self, byte: u8, sink: &mut S) -> bool {
        match self.escape_state {
            EscapeState::None => unreachable!("the caller checked for an open escape"),
            EscapeState::Escape => match byte {
                b'[' => {
                    sink.record_transform(TransformKind::EscapeByte, byte);
                    self.record_escape_byte(byte);
                    self.escape_state = EscapeState::Csi;
                    true
                }
                b']' => {
                    sink.record_transform(TransformKind::EscapeByte, byte);
                    self.record_escape_byte(byte);
                    self.escape_state = EscapeState::Osc;
                    true
                }
                _ => {
                    if (0x40..=0x5f).contains(&byte) {
                        sink.record_transform(TransformKind::EscapeByte, byte);
                        self.reset_escape();
                        return true;
                    }
                    self.flush_incomplete_escape(sink);
                    false
                }
            },
            EscapeState::Csi => {
                sink.record_transform(TransformKind::EscapeByte, byte);
                self.record_escape_byte(byte);
                if (0x40..=0x7e).contains(&byte) {
                    self.reset_escape();
                } else if byte < 0x20 || byte == 0x7f {
                    self.flush_incomplete_escape(sink);
                }
                true
            }
            EscapeState::Osc => {
                sink.record_transform(TransformKind::EscapeByte, byte);
                self.record_escape_byte(byte);
                if byte == 0x07 {
                    self.reset_escape();
                } else if byte == 0x1b {
                    self.escape_state = EscapeState::OscEscape;
                }
                true
            }
            EscapeState::OscEscape => {
                sink.record_transform(TransformKind::EscapeByte, byte);
                self.record_escape_byte(byte);
                if byte == b'\\' {
                    self.reset_escape();
                } else if byte != 0x1b {
                    self.escape_state = EscapeState::Osc;
                }
                true
            }
        }
    }

    fn record_escape_byte(&mut self, byte: u8) {
        if self.escape_len < self.escape_bytes.len() {
            self.escape_bytes[self.escape_len] = byte;
            self.escape_len += 1;
        } else {
            self.escape_overflow = true;
        }
    }

    fn flush_incomplete_escape<S: DecoderSink + ?Sized>(&mut self, sink: &mut S) {
        for &byte in &self.escape_bytes[..self.escape_len] {
            if !(0x20..0x7f).contains(&byte) {
                emit_byte_escape(sink, byte);
            } else {
                append_byte(sink, byte);
            }
        }
        if self.escape_overflow {
            sink.append_text("...");
        }
        self.reset_escape();
    }

    fn reset_escape(&mut self) {
        self.escape_state = EscapeState::None;
        self.escape_len = 0;
        self.escape_overflow = false;
    }
}

const fn utf8_sequence_length(first: u8) -> Option<usize> {
    match first {
        0x00..=0x7f => Some(1),
        0xc0..=0xdf => Some(2),
        0xe0..=0xef => Some(3),
        0xf0..=0xf7 => Some(4),
        _ => None,
    }
}

const fn hex_digit(nibble: u8) -> u8 {
    b"0123456789abcdef"[nibble as usize]
}

#[expect(clippy::expect_used, reason = "escapes are built from ASCII")]
fn append_byte<S: DecoderSink + ?Sized>(sink: &mut S, byte: u8) {
    let text = [byte];
    sink.append_text(str::from_utf8(&text).expect(ASCII_ESCAPE));
}

fn emit_escaped_byte<S: DecoderSink + ?Sized>(sink: &mut S, kind: TransformKind, byte: u8) {
    sink.record_transform(kind, byte);
    emit_byte_escape(sink, byte);
}

#[expect(clippy::expect_used, reason = "escapes are built from ASCII")]
fn emit_byte_escape<S: DecoderSink + ?Sized>(sink: &mut S, byte: u8) {
    let escaped = [b'\\', b'x', hex_digit(byte >> 4), hex_digit(byte & 0x0f)];
    sink.append_text(str::from_utf8(&escaped).expect(ASCII_ESCAPE));
}

/// One logical line of command output, with the provenance of what was removed.
#[derive(Debug, Clone)]
pub struct CanonicalRecord {
    /// The stream this line came from.
    pub stream: Stream,
    /// The presentation-safe text of the line.
    pub text: String,
    /// Raw bytes the text does not carry verbatim.
    pub transforms: Vec<TransformEvent>,
    /// Whether a newline closed the line.
    pub terminated: bool,
}

impl CanonicalRecord {
    fn new(stream: Stream) -> Self {
        Self {
            stream,
            text: String::new(),
            transforms: Vec::new(),
            terminated: false,
        }
    }
}

/// The complete canonical projection of a command's two output streams.
#[derive(Debug, Clone, Default)]
pub struct CanonicalOutput {
    records: Vec<CanonicalRecord>,
    decoders: [Decoder; 2],
    open_record_indices: [Option<usize>; 2],
}

impl CanonicalOutput {
    /// The records collected so far, in the order their streams claimed them.
    #[must_use]
    pub fn records(&self) -> &[CanonicalRecord] {
        &self.records
    }

    /// Feeds one chunk of raw bytes from one stream.
    pub fn append(&mut self, stream: Stream, raw: &[u8]) {
        let slot = stream.index();
        let mut decoder = std::mem::take(&mut self.decoders[slot]);
        let mut sink = CollectorSink { output: self, stream };
        // Reserve source ownership before decoding. A callback may contain only
        // a partial UTF-8/escape sequence, but a later callback on the other
        // stream must not overtake its eventual visible record.
        if !raw.is_empty() {
            sink.begin_record();
        }
        decoder.append(raw, &mut sink);
        self.decoders[slot] = decoder;
    }

    /// Flushes both decoders and drops a trailing record that never became text.
    pub fn finish(&mut self) {
        for stream in Stream::ALL {
            let slot = stream.index();
            let mut decoder = std::mem::take(&mut self.decoders[slot]);
            let mut sink = CollectorSink { output: self, stream };
            decoder.finish(&mut sink);
            self.decoders[slot] = decoder;

            if let Some(record_index) = self.open_record_indices[slot] {
                let record = &self.records[record_index];
                if record.text.is_empty() && !record.terminated {
                    self.remove_record(record_index);
                }
            }
            self.open_record_indices[slot] = None;
        }
    }

    fn remove_record(&mut self, record_index: usize) {
        self.records.remove(record_index);
        for maybe_index in &mut self.open_record_indices {
            let Some(index) = *maybe_index else { continue };
            if index == record_index {
                *maybe_index = None;
            } else if index > record_index {
                *maybe_index = Some(index - 1);
            }
        }
    }
}

/// Two projections are equal when they carry the same visible text and the same
/// removal provenance, whether or not a final newline closed the last line.
impl PartialEq for CanonicalOutput {
    fn eq(&self, other: &Self) -> bool {
        self.records.len() == other.records.len()
            && self.records.iter().zip(other.records.iter()).all(|(left, right)| {
                left.stream == right.stream && left.text == right.text && left.transforms == right.transforms
            })
    }
}

impl Eq for CanonicalOutput {}

struct CollectorSink<'output> {
    output: &'output mut CanonicalOutput,
    stream: Stream,
}

impl CollectorSink<'_> {
    fn begin_record(&mut self) {
        let _ = self.ensure_open_record();
    }

    fn ensure_open_record(&mut self) -> usize {
        let slot = self.stream.index();
        if let Some(record_index) = self.output.open_record_indices[slot] {
            return record_index;
        }
        self.output.records.push(CanonicalRecord::new(self.stream));
        let record_index = self.output.records.len() - 1;
        self.output.open_record_indices[slot] = Some(record_index);
        record_index
    }
}

impl DecoderSink for CollectorSink<'_> {
    fn append_text(&mut self, text: &str) {
        let index = self.ensure_open_record();
        self.output.records[index].text.push_str(text);
    }

    fn append_plain_text(&mut self, text: &str) {
        self.append_text(text);
    }

    fn record_transform(&mut self, kind: TransformKind, byte: u8) {
        let index = self.ensure_open_record();
        let record = &mut self.output.records[index];
        record.transforms.push(TransformEvent {
            visible_offset: record.text.len(),
            kind,
            byte,
        });
    }

    fn finish_line(&mut self) {
        let slot = self.stream.index();
        let index = self.ensure_open_record();
        self.output.records[index].terminated = true;
        self.output.open_record_indices[slot] = None;
    }

    fn replace_line(&mut self) {
        let index = self.ensure_open_record();
        let record = &mut self.output.records[index];
        record.text.clear();
        record.transforms.clear();
        record.terminated = false;
    }
}

/// Parses the complete foreground command result grammar and returns its
/// canonical stdout/stderr records. Ambiguous or partial envelopes return
/// `None` so callers retain ordered replay evidence instead of guessing.
#[must_use]
pub fn canonicalize_foreground_result(result: &str) -> Option<CanonicalOutput> {
    let status_end = result.find('\n')?;
    if !valid_foreground_status(&result[..status_end]) {
        return None;
    }

    let mut remaining = &result[status_end + 1..];
    let mut output = CanonicalOutput::default();
    if remaining == "(no output)\n" {
        output.finish();
        return Some(output);
    }

    let mut parsed_any = false;
    for stream in Stream::ALL {
        let label = stream.label();
        let open = format!("<{label}>\n");
        let Some(body_and_tail) = remaining.strip_prefix(open.as_str()) else {
            continue;
        };

        let close = format!("\n</{label}>\n");
        let close_start = body_and_tail.find(close.as_str())?;
        output.append(stream, &body_and_tail.as_bytes()[..close_start]);
        remaining = &body_and_tail[close_start + close.len()..];
        parsed_any = true;
    }
    if !parsed_any || !remaining.is_empty() {
        return None;
    }
    output.finish();
    Some(output)
}

/// Whether the first line of a finished-result envelope is a status this
/// grammar defines.
#[must_use]
pub fn valid_foreground_status(status: &str) -> bool {
    if status == "process finished" {
        return true;
    }
    for prefix in ["exit_code=", "signal="] {
        let Some(value) = status.strip_prefix(prefix) else {
            continue;
        };
        return value.parse::<i64>().is_ok();
    }
    false
}

#[cfg(test)]
mod tests;
