//! One decode of each frame of a conversation log, shared by every reader of
//! that log.
//!
//! The recovery scan, the canonical-checkpoint scan, the replay, the archive
//! load and the usage totals each read the same frames for their own purpose.
//! Each decode is a pure function of the line's bytes, so a reader that holds
//! the whole log decodes it once here and they all look the answers up,
//! keyed by where the line sits in the text.

use std::borrow::Cow;

use crate::canonical_checkpoint::FrameFacts;
use crate::conversation_event::{ConversationEnvelope, ConversationEventError};

/// What one line of the log decoded to.
struct Line {
    /// Where the line starts in the text.
    start: usize,
    /// The line's length, its newline included.
    len: usize,
    /// The line's length without its newline.
    payload_len: usize,
    /// Whether the line is a read-projection frame.
    read_projection: bool,
    /// The frame, or why the line is not one.
    facts: Result<FrameFacts, ConversationEventError>,
}

/// The decoded lines of one log text.
///
/// A line that is not a slice of this text exactly as it was split, such as
/// one cut short by a length bound, is decoded on the spot, as it would be
/// without this, so a lookup never answers for bytes other than its own.
pub(crate) struct LogFrames<'text> {
    text: &'text str,
    lines: Vec<Line>,
}

impl<'text> LogFrames<'text> {
    /// Decodes every line of `text` once.
    pub(crate) fn decode(text: &'text str) -> Self {
        let mut lines = Vec::new();
        let mut start = 0;
        for line in text.split_inclusive('\n') {
            let payload = line.trim_end_matches('\n');
            let (read_projection, value) = crate::canonical_checkpoint::read_projection_and_json(payload);
            let facts = crate::conversation_event::frame_payload(line)
                .and(value)
                .and_then(|value| {
                    crate::conversation_event::parse_envelope(&value).map(|envelope| FrameFacts::of(envelope, &value))
                });
            lines.push(Line {
                start,
                len: line.len(),
                payload_len: payload.len(),
                read_projection,
                facts,
            });
            start += line.len();
        }
        Self { text, lines }
    }

    /// Answers every lookup by decoding the line on the spot, for a reader
    /// that walks the log once and has nothing to share.
    pub(crate) const fn lazy(text: &'text str) -> Self {
        Self {
            text,
            lines: Vec::new(),
        }
    }

    /// The decoded line that `line` is, when it is one of this text's lines.
    fn line(&self, line: &str) -> Option<&Line> {
        if self.lines.is_empty() {
            return None;
        }
        let start = (line.as_ptr() as usize).checked_sub(self.text.as_ptr() as usize)?;
        if start.checked_add(line.len())? > self.text.len() {
            return None;
        }
        let index = self.lines.binary_search_by_key(&start, |decoded| decoded.start).ok()?;
        self.lines.get(index)
    }

    /// Whether `payload`, a line without its newline, is a read-projection
    /// frame; [`crate::canonical_checkpoint::is_read_projection_frame`].
    pub(crate) fn read_projection(&self, payload: &str) -> bool {
        match self.line(payload) {
            Some(decoded) if decoded.payload_len == payload.len() => decoded.read_projection,
            _ => crate::canonical_checkpoint::is_read_projection_frame(payload),
        }
    }

    /// What the canonical scan needs from the frame `line`.
    pub(crate) fn facts(&self, line: &str) -> Result<Cow<'_, FrameFacts>, ConversationEventError> {
        match self.line(line) {
            Some(decoded) if decoded.len == line.len() => decoded.facts.as_ref().map(Cow::Borrowed).map_err(|e| *e),
            _ => {
                let (envelope, value) = crate::conversation_event::decode_conversation_envelope_and_value(line)?;
                Ok(Cow::Owned(FrameFacts::of(envelope, &value)))
            }
        }
    }

    /// The frame `line`; [`crate::conversation_event::decode_conversation_envelope`].
    pub(crate) fn envelope(&self, line: &str) -> Result<Cow<'_, ConversationEnvelope>, ConversationEventError> {
        match self.line(line) {
            Some(decoded) if decoded.len == line.len() => decoded
                .facts
                .as_ref()
                .map(|facts| Cow::Borrowed(&facts.envelope))
                .map_err(|e| *e),
            _ => crate::conversation_event::decode_conversation_envelope(line).map(Cow::Owned),
        }
    }
}

#[cfg(test)]
#[path = "log_frames_tests.rs"]
mod tests;
