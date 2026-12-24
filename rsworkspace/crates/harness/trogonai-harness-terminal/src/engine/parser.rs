//! The byte stream in: the state machine that turns terminal output into grid
//! writes, and the few sequences the grid answers back.

use trogonai_harness_text::width::display_unit_at;

use crate::limits::MAX_CELL_TEXT_BYTES;

use super::hyperlink::{HYPERLINK_COMPACT_INTERVAL, HyperlinkResource};
use super::reply::{FeedMode, FeedResult, FeedSink, FeedStats, ProtocolReply};
use super::{
    Grid, MAX_COMBINING_POOL_BYTES, MAX_CSI_INTERMEDIATES, MAX_CSI_PARAMS, MAX_HYPERLINK_POOL_BYTES, MAX_POOL_ENTRIES,
    MAX_REPLY_EFFECT_BYTES, MAX_REPLY_EFFECT_TOTAL_BYTES, MAX_REPLY_EFFECTS, MAX_STRING_BYTES, MAX_SYNC_BYTES, State,
};

/// A byte stream a grid will not accept.
///
/// Every variant is a bound being reached rather than a malformed sequence:
/// unknown and truncated sequences are the terminal's normal diet and are
/// dropped silently, exactly as a real terminal drops them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, thiserror::Error)]
pub enum FeedError {
    /// A DEC-2026 block buffered more than [`MAX_SYNC_BYTES`] bytes without
    /// ever ending.
    #[error("a synchronized update is at most {MAX_SYNC_BYTES} buffered bytes")]
    SynchronizedUpdateTooLarge,
    /// The parser stopped making progress, which no input should be able to
    /// provoke.
    #[error("the parser consumed nothing and would not advance")]
    InvalidParserState,
    /// A CSI sequence carried more than [`MAX_CSI_PARAMS`] parameters.
    #[error("a control sequence carries at most {MAX_CSI_PARAMS} parameters")]
    TooManyCsiParameters,
    /// A CSI sequence carried more than [`MAX_CSI_INTERMEDIATES`] intermediate
    /// bytes.
    #[error("a control sequence carries at most {MAX_CSI_INTERMEDIATES} intermediate bytes")]
    TooManyCsiIntermediates,
    /// An OSC or DCS payload ran past [`MAX_STRING_BYTES`] without terminating.
    #[error("a control string is at most {MAX_STRING_BYTES} bytes")]
    ControlStringTooLarge,
    /// One feed tried to answer with more replies, or more reply bytes, than a
    /// feed may produce.
    #[error("a feed answers with at most {MAX_REPLY_EFFECTS} replies totalling {MAX_REPLY_EFFECT_TOTAL_BYTES} bytes")]
    ReplyEffectCapacityExceeded,
    /// The grid's hyperlink pool is full.
    #[error("the hyperlink pool is full")]
    HyperlinkPoolCapacityExceeded,
    /// The grid's combining-mark pool is full.
    #[error("the combining-mark pool is full")]
    CombiningPoolCapacityExceeded,
}

impl Grid {
    /// Feeds bytes in as a replayed journal, discarding what the grid would
    /// have answered.
    ///
    /// # Errors
    ///
    /// Returns a [`FeedError`] when the byte stream reaches one of the grid's
    /// bounds.
    pub fn feed(&mut self, bytes: &[u8]) -> Result<(), FeedError> {
        self.feed_mode(bytes, FeedMode::JournalReplay).map(drop)
    }

    /// Feeds bytes in, reporting what they touched and what the grid answers.
    ///
    /// # Errors
    ///
    /// Returns a [`FeedError`] when the byte stream reaches one of the grid's
    /// bounds.
    pub fn feed_mode(&mut self, bytes: &[u8], mode: FeedMode) -> Result<FeedResult, FeedError> {
        let mut result = FeedResult::default();
        self.feed_bytes(bytes, &mut FeedSink::of(&mut result, mode))?;
        Ok(result)
    }

    /// Feeds replayed bytes in, adding what they touched to `stats`.
    ///
    /// # Errors
    ///
    /// Returns a [`FeedError`] when the byte stream reaches one of the grid's
    /// bounds.
    pub fn feed_with_stats(&mut self, bytes: &[u8], stats: &mut FeedStats) -> Result<(), FeedError> {
        self.feed_bytes(bytes, &mut FeedSink { stats, replies: None })
    }

    /// Runs the parser over the bytes, holding back whatever falls inside a
    /// DEC-2026 block until the block closes.
    fn feed_bytes(&mut self, bytes: &[u8], sink: &mut FeedSink<'_>) -> Result<(), FeedError> {
        const RESET: &[u8] = b"\x1b[?2026l";

        let mut remaining = bytes;
        while !remaining.is_empty() {
            if !self.defer_sync_updates || !self.sync_active {
                let consumed = self.feed_direct(remaining, self.defer_sync_updates, sink)?;
                if consumed == 0 {
                    return Err(FeedError::InvalidParserState);
                }
                remaining = &remaining[consumed..];
                if !self.defer_sync_updates || !self.sync_active {
                    continue;
                }
                if remaining.is_empty() {
                    break;
                }
            }

            if self.sync_buffer.len() >= MAX_SYNC_BYTES {
                return Err(FeedError::SynchronizedUpdateTooLarge);
            }
            self.sync_buffer.push(remaining[0]);
            remaining = &remaining[1..];
            if !self.sync_buffer.ends_with(RESET) {
                continue;
            }

            self.sync_buffer.truncate(self.sync_buffer.len() - RESET.len());
            let buffered = core::mem::take(&mut self.sync_buffer);
            self.sync_active = false;
            let replayed = self.feed_direct(&buffered, false, sink);
            self.sync_buffer = buffered;
            let buffered_len = self.sync_buffer.len();
            self.sync_buffer.clear();
            if replayed? != buffered_len {
                return Err(FeedError::InvalidParserState);
            }
        }
        Ok(())
    }

    /// Runs the parser over the bytes with no DEC-2026 buffering, reporting how
    /// many it consumed.
    ///
    /// With `stop_on_sync_start`, it returns as soon as a sequence opens a
    /// synchronized update, so the caller can start buffering the rest.
    fn feed_direct(
        &mut self,
        bytes: &[u8],
        stop_on_sync_start: bool,
        sink: &mut FeedSink<'_>,
    ) -> Result<usize, FeedError> {
        let mut index = 0;
        while index < bytes.len() {
            let byte = bytes[index];
            if byte == 0x18 || byte == 0x1a {
                if self.utf8_len != 0 {
                    self.write_pending_utf8(sink)?;
                }
                self.cancel_control_sequence();
                index += 1;
                continue;
            }
            match self.state {
                State::Normal => {
                    if self.utf8_len != 0 {
                        index += self.complete_pending_utf8(&bytes[index..], sink)?;
                        continue;
                    }
                    if byte == 0x1b {
                        self.last_printable_idx = None;
                        self.state = State::Escape;
                        index += 1;
                        continue;
                    }
                    let expected = utf8_sequence_length(byte);
                    if expected > 1
                        && index + usize::from(expected) > bytes.len()
                        && all_utf8_continuations(&bytes[index + 1..])
                    {
                        let tail = &bytes[index..];
                        self.utf8_buffer[..tail.len()].copy_from_slice(tail);
                        self.utf8_len = u8::try_from(tail.len()).unwrap_or(u8::MAX);
                        self.utf8_expected = expected;
                        return Ok(bytes.len());
                    }
                    index += self.write_byte(bytes, index, sink)?;
                }
                State::Escape => {
                    self.dispatch_escape(byte, sink);
                    index += 1;
                }
                State::Csi => {
                    if matches!(byte, b'?' | b'>' | b'<' | b'=')
                        && self.csi_param_count == 0
                        && !self.csi_has_digit
                        && self.csi_intermediate_count == 0
                    {
                        if self.csi_private == 0 {
                            self.csi_private = byte;
                        }
                        index += 1;
                        continue;
                    }
                    if byte.is_ascii_digit() {
                        let slot = &mut self.csi_params[usize::from(self.csi_param_count)];
                        *slot = slot.saturating_mul(10).saturating_add(u16::from(byte - b'0'));
                        self.csi_has_digit = true;
                        index += 1;
                        continue;
                    }
                    if byte == b';' || byte == b':' {
                        if usize::from(self.csi_param_count) + 1 >= MAX_CSI_PARAMS {
                            return Err(FeedError::TooManyCsiParameters);
                        }
                        self.csi_param_count += 1;
                        self.csi_has_digit = false;
                        index += 1;
                        continue;
                    }
                    if (0x20..=0x2f).contains(&byte) {
                        if usize::from(self.csi_intermediate_count) >= MAX_CSI_INTERMEDIATES {
                            return Err(FeedError::TooManyCsiIntermediates);
                        }
                        self.csi_intermediates[usize::from(self.csi_intermediate_count)] = byte;
                        self.csi_intermediate_count += 1;
                        index += 1;
                        continue;
                    }
                    if !(0x40..=0x7e).contains(&byte) {
                        self.cancel_control_sequence();
                        index += 1;
                        continue;
                    }
                    if self.csi_has_digit || self.csi_param_count > 0 {
                        self.csi_param_count += 1;
                    }
                    self.dispatch_csi(byte, sink)?;
                    self.state = State::Normal;
                    index += 1;
                    if stop_on_sync_start && self.sync_active {
                        return Ok(index);
                    }
                }
                State::Osc => {
                    if byte == 0x07 {
                        self.dispatch_osc_and_finish()?;
                    } else if byte == 0x1b {
                        self.osc_saw_esc = true;
                    } else if self.osc_saw_esc && byte == b'\\' {
                        self.dispatch_osc_and_finish()?;
                    } else {
                        if self.osc_saw_esc {
                            append_bounded(&mut self.osc_buffer, 0x1b)?;
                            self.osc_saw_esc = false;
                        }
                        append_bounded(&mut self.osc_buffer, byte)?;
                    }
                    index += 1;
                }
                State::Dcs => {
                    if byte == 0x1b {
                        self.dcs_saw_esc = true;
                    } else if self.dcs_saw_esc && byte == b'\\' {
                        self.dispatch_dcs_and_finish(sink)?;
                    } else {
                        if self.dcs_saw_esc {
                            append_bounded(&mut self.dcs_buffer, 0x1b)?;
                            self.dcs_saw_esc = false;
                        }
                        append_bounded(&mut self.dcs_buffer, byte)?;
                    }
                    index += 1;
                }
            }
        }
        Ok(index)
    }

    /// Acts on the byte after `\x1b`, and leaves the parser wherever that byte
    /// puts it.
    fn dispatch_escape(&mut self, byte: u8, sink: &mut FeedSink<'_>) {
        match byte {
            b'[' => {
                self.reset_csi();
                self.state = State::Csi;
                return;
            }
            b']' => {
                self.osc_saw_esc = false;
                self.osc_buffer.clear();
                self.state = State::Osc;
                return;
            }
            b'P' => {
                self.dcs_saw_esc = false;
                self.dcs_buffer.clear();
                self.state = State::Dcs;
                return;
            }
            b'7' => self.save_cursor(),
            b'8' => self.restore_cursor(),
            b'D' => {
                self.pending_wrap = false;
                self.advance_row_or_scroll(sink);
            }
            b'E' => {
                self.pending_wrap = false;
                self.cursor_col = 1;
                self.advance_row_or_scroll(sink);
            }
            b'M' => {
                self.pending_wrap = false;
                self.reverse_index(sink);
            }
            b'H' => self.tab_stops[usize::from(self.cursor_col) - 1] = true,
            b'=' => self.application_keypad = true,
            b'>' => self.application_keypad = false,
            b'c' => self.reset_terminal(),
            _ => {}
        }
        self.state = State::Normal;
    }

    /// Forgets whatever parameters a CSI sequence had accumulated.
    pub(super) fn reset_csi(&mut self) {
        self.csi_params = [0; MAX_CSI_PARAMS];
        self.csi_param_count = 0;
        self.csi_has_digit = false;
        self.csi_private = 0;
        self.csi_intermediates = [0; MAX_CSI_INTERMEDIATES];
        self.csi_intermediate_count = 0;
    }

    /// Feeds continuation bytes into a multi-byte character split across two
    /// feeds, reporting how many of them it took.
    ///
    /// A byte that is not a continuation abandons the character: the bytes
    /// held are written as replacement characters and the byte is left for the
    /// caller to read again as the start of something new.
    fn complete_pending_utf8(&mut self, bytes: &[u8], sink: &mut FeedSink<'_>) -> Result<usize, FeedError> {
        if bytes.is_empty() {
            return Ok(0);
        }
        let held = usize::from(self.utf8_len);
        let needed = usize::from(self.utf8_expected) - held;
        let count = bytes
            .iter()
            .take(needed)
            .take_while(|byte| **byte & 0xc0 == 0x80)
            .count();
        self.utf8_buffer[held..held + count].copy_from_slice(&bytes[..count]);
        self.utf8_len += u8::try_from(count).unwrap_or(u8::MAX);
        if self.utf8_len == self.utf8_expected || count < bytes.len() {
            self.write_pending_utf8(sink)?;
        }
        Ok(count)
    }

    /// Writes the pending bytes as they would be written had they arrived in
    /// one read: a valid sequence as its character, and a broken or
    /// interrupted one as one replacement character per byte.
    fn write_pending_utf8(&mut self, sink: &mut FeedSink<'_>) -> Result<(), FeedError> {
        let pending = self.utf8_buffer;
        let length = usize::from(self.utf8_len);
        self.utf8_len = 0;
        self.utf8_expected = 0;
        let mut index = 0;
        while index < length {
            index += self.write_byte(&pending[..length], index, sink)?;
        }
        Ok(())
    }

    /// Answers a terminated DECRQSS query and ends the sequence.
    fn dispatch_dcs_and_finish(&mut self, sink: &mut FeedSink<'_>) -> Result<(), FeedError> {
        let outcome = self.dispatch_dcs(sink);
        self.cancel_control_sequence();
        outcome
    }

    /// Answers a DECRQSS query, ignoring every other DCS payload.
    fn dispatch_dcs(&mut self, sink: &mut FeedSink<'_>) -> Result<(), FeedError> {
        let Some(query) = self.dcs_buffer.strip_prefix(b"$q") else {
            return Ok(());
        };
        let reply = match query {
            b"m" => "\x1bP1$r0m\x1b\\".to_owned(),
            b"r" => format!("\x1bP1$r{};{}r\x1b\\", self.scroll_top, self.scroll_bottom),
            _ => "\x1bP0$r\x1b\\".to_owned(),
        };
        append_reply(sink, reply)
    }

    /// Ends whatever control sequence was in progress, keeping nothing.
    pub(super) fn cancel_control_sequence(&mut self) {
        self.state = State::Normal;
        self.reset_csi();
        self.osc_saw_esc = false;
        self.osc_buffer.clear();
        self.dcs_saw_esc = false;
        self.dcs_buffer.clear();
    }

    /// Acts on a terminated OSC payload and ends the sequence.
    fn dispatch_osc_and_finish(&mut self) -> Result<(), FeedError> {
        let outcome = self.dispatch_osc();
        self.cancel_control_sequence();
        outcome
    }

    /// Handles a terminated OSC 8 payload and ignores every other OSC code.
    ///
    /// An empty URI closes the active link; a non-empty one opens it.
    fn dispatch_osc(&mut self) -> Result<(), FeedError> {
        let payload = &self.osc_buffer;
        let Some(rest) = payload.strip_prefix(b"8;") else {
            return Ok(());
        };
        let Some(separator) = rest.iter().position(|byte| *byte == b';') else {
            return Ok(());
        };
        let params = rest[..separator].to_vec();
        let uri = rest[separator + 1..].to_vec();
        if uri.is_empty() {
            self.clear_active_hyperlink();
            return Ok(());
        }

        // A repeated open with the same parameters resumes one logical link;
        // different ids on the same URI stay separate links on the terminal.
        if let Some(index) = self
            .hyperlink_pool
            .iter()
            .position(|known| known.matches(&uri, &params))
        {
            self.active_hyperlink_params = params;
            self.current_style.hyperlink_id = u32::try_from(index + 1).unwrap_or(u32::MAX);
            return Ok(());
        }
        if uri.len() > MAX_STRING_BYTES {
            return Err(FeedError::HyperlinkPoolCapacityExceeded);
        }
        let link = HyperlinkResource::new(uri, params);
        if self.hyperlink_pool.len() >= self.next_hyperlink_compaction_at {
            self.compact_and_reschedule_hyperlinks();
        }
        if !self.hyperlink_pool_admits(&link) {
            self.compact_and_reschedule_hyperlinks();
            if !self.hyperlink_pool_admits(&link) {
                return Err(FeedError::HyperlinkPoolCapacityExceeded);
            }
        }
        self.hyperlink_pool_bytes += link.byte_len();
        self.active_hyperlink_params = link.params().to_vec();
        self.hyperlink_pool.push(link);
        self.current_style.hyperlink_id = u32::try_from(self.hyperlink_pool.len()).unwrap_or(u32::MAX);
        Ok(())
    }

    /// Whether the pool has room for one more link of this size.
    fn hyperlink_pool_admits(&self, link: &HyperlinkResource) -> bool {
        self.hyperlink_pool.len() < MAX_POOL_ENTRIES
            && link.byte_len() <= MAX_HYPERLINK_POOL_BYTES.saturating_sub(self.hyperlink_pool_bytes)
    }

    /// Drops unused links and schedules the next scan one interval later.
    fn compact_and_reschedule_hyperlinks(&mut self) {
        self.compact_hyperlink_pool();
        self.next_hyperlink_compaction_at =
            MAX_POOL_ENTRIES.min(self.hyperlink_pool.len() + HYPERLINK_COMPACT_INTERVAL);
    }

    /// Closes the active hyperlink, so following cells belong to no link.
    fn clear_active_hyperlink(&mut self) {
        self.active_hyperlink_params.clear();
        self.current_style.hyperlink_id = 0;
    }

    /// The combining marks a [`Cell`]'s suffix id names, or `None` for the
    /// sentinel "no marks" id.
    ///
    /// [`Cell`]: super::Cell
    #[must_use]
    pub fn combining_suffix(&self, id: u32) -> Option<&str> {
        let index = usize::try_from(id.checked_sub(1)?).ok()?;
        self.combining_suffix_pool.get(index).map(String::as_str)
    }

    /// Adds combining marks to whatever the cell already carries.
    ///
    /// # Errors
    ///
    /// Returns [`FeedError::CombiningPoolCapacityExceeded`] once one cell's
    /// text, or the pool as a whole, would grow past its bound.
    pub(super) fn append_combining_suffix(&mut self, cell_idx: usize, marks: &str) -> Result<(), FeedError> {
        let existing = self
            .combining_suffix(self.cells[cell_idx].combining_suffix_id)
            .unwrap_or_default();
        let combined_len = existing
            .len()
            .checked_add(marks.len())
            .ok_or(FeedError::CombiningPoolCapacityExceeded)?;
        let known = self.combining_suffix_pool.iter().position(|candidate| {
            candidate.len() == combined_len && candidate.starts_with(existing) && candidate[existing.len()..] == *marks
        });
        if let Some(index) = known {
            self.cells[cell_idx].combining_suffix_id = u32::try_from(index + 1).unwrap_or(u32::MAX);
            return Ok(());
        }
        if combined_len > MAX_CELL_TEXT_BYTES
            || self.combining_suffix_pool.len() >= MAX_POOL_ENTRIES
            || self.combining_pool_bytes > MAX_COMBINING_POOL_BYTES - combined_len
        {
            return Err(FeedError::CombiningPoolCapacityExceeded);
        }
        let mut combined = String::with_capacity(combined_len);
        combined.push_str(existing);
        combined.push_str(marks);
        self.combining_pool_bytes += combined.len();
        self.combining_suffix_pool.push(combined);
        self.cells[cell_idx].combining_suffix_id = u32::try_from(self.combining_suffix_pool.len()).unwrap_or(u32::MAX);
        Ok(())
    }

    /// Whether the grid is between control sequences rather than part-way
    /// through one.
    #[must_use]
    pub const fn at_control_sequence_boundary(&self) -> bool {
        matches!(self.state, State::Normal) && !self.sync_active
    }

    /// Feeds the bytes that resume a transcript, then puts the cursor back
    /// where the transcript left it.
    ///
    /// # Errors
    ///
    /// Returns [`FeedError`] for a byte stream that reaches one of the grid's
    /// bounds, and
    /// [`InvalidTranscriptTransition`](RestorePresentationFailedError::InvalidTranscriptTransition)
    /// when the resume bytes end part-way through a sequence.
    pub fn restore_presentation_boundary(
        &mut self,
        resume_bytes: &[u8],
        cursor_col: u16,
        pending_wrap: bool,
    ) -> Result<(), RestorePresentationFailedError> {
        debug_assert!(self.at_control_sequence_boundary());
        self.feed(resume_bytes)?;
        if !self.at_control_sequence_boundary() {
            return Err(RestorePresentationFailedError::InvalidTranscriptTransition);
        }
        self.cursor_col = cursor_col.clamp(1, self.cols);
        self.pending_wrap = pending_wrap;
        Ok(())
    }
}

/// Resuming a transcript at a point the grid cannot be put back to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, thiserror::Error)]
pub enum RestorePresentationFailedError {
    /// The resume bytes reached one of the grid's bounds.
    #[error(transparent)]
    Feed(#[from] FeedError),
    /// The resume bytes ended part-way through a control sequence, so the
    /// cursor the transcript recorded is not the cursor the grid would have.
    #[error("the resume bytes end part-way through a control sequence")]
    InvalidTranscriptTransition,
}

/// The name [`RestorePresentationFailedError`] had before every error type ended in `Error`.
pub type RestorePresentationFailed = RestorePresentationFailedError;

/// Queues a reply for whatever asked, when anything is listening.
pub(super) fn append_reply(sink: &mut FeedSink<'_>, reply: String) -> Result<(), FeedError> {
    let Some(replies) = sink.replies.as_mut() else {
        return Ok(());
    };
    let total: usize = replies.iter().map(|queued| queued.bytes.len()).sum();
    if reply.is_empty()
        || reply.len() > MAX_REPLY_EFFECT_BYTES
        || replies.len() >= MAX_REPLY_EFFECTS
        || total > MAX_REPLY_EFFECT_TOTAL_BYTES - reply.len()
    {
        return Err(FeedError::ReplyEffectCapacityExceeded);
    }
    replies.push(ProtocolReply { bytes: reply });
    Ok(())
}

/// Adds one byte to a control string, refusing to let it grow without bound.
fn append_bounded(buffer: &mut Vec<u8>, byte: u8) -> Result<(), FeedError> {
    if buffer.len() >= MAX_STRING_BYTES {
        return Err(FeedError::ControlStringTooLarge);
    }
    buffer.push(byte);
    Ok(())
}

/// How many bytes the character starting with this byte spans, or one for a
/// byte that starts no character at all.
fn all_utf8_continuations(bytes: &[u8]) -> bool {
    bytes.iter().all(|byte| byte & 0xc0 == 0x80)
}

pub(super) fn utf8_sequence_length(byte: u8) -> u8 {
    match byte {
        0x00..=0x7f => 1,
        0xc2..=0xdf => 2,
        0xe0..=0xef => 3,
        0xf0..=0xf4 => 4,
        _ => 1,
    }
}

/// One thing the terminal draws, measured over bytes that need not be text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct ByteDisplayUnit {
    /// How many bytes it spans.
    pub(super) byte_len: usize,
    /// How many cells it occupies.
    pub(super) cell_width: usize,
}

use crate::engine::constants::{REPLACEMENT_RUNE, REPLACEMENT_UNIT};

/// What the terminal draws at `start`, over bytes that need not be text.
///
/// A run that is not valid UTF-8 is not something a terminal can draw, and
/// nothing valid spans an invalid byte, so the lookahead stops there.
pub(super) fn display_unit_at_bytes(bytes: &[u8], start: usize) -> ByteDisplayUnit {
    let tail = &bytes[start..];
    let valid = match core::str::from_utf8(tail) {
        Ok(text) => text,
        Err(error) => core::str::from_utf8(&tail[..error.valid_up_to()]).unwrap_or_default(),
    };
    if valid.is_empty() {
        return REPLACEMENT_UNIT;
    }
    let unit = display_unit_at(valid, 0);
    ByteDisplayUnit {
        byte_len: unit.byte_len(),
        cell_width: unit.cell_width(),
    }
}

/// One character decoded from a byte stream, and how many bytes it spanned.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct DecodedRune {
    /// The character, or `U+FFFD` for bytes that are not one.
    pub(super) codepoint: char,
    /// How many bytes it took, always one for `U+FFFD`.
    pub(super) len: usize,
}

/// The character at `start`, or a replacement character for one byte of
/// whatever is there instead.
pub(super) fn decode_utf8(bytes: &[u8], start: usize) -> DecodedRune {
    let byte = bytes[start];
    let sequence_len = usize::from(utf8_sequence_length(byte));
    if sequence_len <= 1 || start + sequence_len > bytes.len() {
        return DecodedRune {
            codepoint: if byte < 0x80 {
                char::from(byte)
            } else {
                char::REPLACEMENT_CHARACTER
            },
            len: 1,
        };
    }
    match core::str::from_utf8(&bytes[start..start + sequence_len]) {
        Ok(text) => match text.chars().next() {
            Some(codepoint) => DecodedRune {
                codepoint,
                len: sequence_len,
            },
            None => REPLACEMENT_RUNE,
        },
        Err(_) => REPLACEMENT_RUNE,
    }
}

#[cfg(test)]
mod tests;
