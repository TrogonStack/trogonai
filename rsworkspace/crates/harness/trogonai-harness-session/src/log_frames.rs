//! One decode of each frame of a conversation log, shared by every reader of
//! that log.
//!
//! The recovery scan, the canonical-checkpoint scan, the replay, the archive
//! load and the usage totals each read the same frames for their own purpose.
//! Each decode is a pure function of the line's bytes, so a reader that holds
//! the whole log decodes it once here and they all look the answers up,
//! keyed by where the line sits in the text.
//!
//! The last reader moves the frames out instead of copying them, so a large log
//! and the history built from it are not both held in memory.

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
    /// The frame, or why the line is not one. `None` once the last reader has
    /// moved it out. Boxed so that moving it out gives its memory back while the
    /// other lines are still held.
    facts: Option<Result<Box<FrameFacts>, ConversationEventError>>,
}

/// Whether a reader is the last to need the frames it reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FrameUse {
    /// Another reader follows, so each frame is copied.
    Shared,
    /// No reader follows, so each frame is moved out.
    Last,
}

/// The decoded lines of one log text.
///
/// A line that is not a slice of this text exactly as it was split, such as
/// one cut short by a length bound, is decoded on the spot, as it would be
/// without this, so a lookup never answers for bytes other than its own. So is a
/// line whose frame was moved out.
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
                    crate::conversation_event::parse_envelope(&value)
                        .map(|envelope| Box::new(FrameFacts::of(envelope, &value)))
                });
            lines.push(Line {
                start,
                len: line.len(),
                payload_len: payload.len(),
                read_projection,
                facts: Some(facts),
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

    /// Where the decoded line starting where `line` does is kept, when `line`
    /// is a slice of this text.
    fn index(&self, line: &str) -> Option<usize> {
        if self.lines.is_empty() {
            return None;
        }
        let start = (line.as_ptr() as usize).checked_sub(self.text.as_ptr() as usize)?;
        if start.checked_add(line.len())? > self.text.len() {
            return None;
        }
        self.lines.binary_search_by_key(&start, |decoded| decoded.start).ok()
    }

    /// The decoded line that `line` starts, when it is one of this text's lines.
    fn line(&self, line: &str) -> Option<&Line> {
        self.lines.get(self.index(line)?)
    }

    /// What the whole line `line` decoded to, when it is still held.
    fn held(&self, line: &str) -> Option<Result<&FrameFacts, ConversationEventError>> {
        let decoded = self.line(line).filter(|decoded| decoded.len == line.len())?;
        Some(decoded.facts.as_ref()?.as_deref().map_err(|error| *error))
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
        match self.held(line) {
            Some(facts) => facts.map(Cow::Borrowed),
            None => {
                let (envelope, value) = crate::conversation_event::decode_conversation_envelope_and_value(line)?;
                Ok(Cow::Owned(FrameFacts::of(envelope, &value)))
            }
        }
    }

    /// The frame `line`; [`crate::conversation_event::decode_conversation_envelope`].
    pub(crate) fn envelope(&self, line: &str) -> Result<Cow<'_, ConversationEnvelope>, ConversationEventError> {
        match self.held(line) {
            Some(facts) => facts.map(|facts| Cow::Borrowed(&facts.envelope)),
            None => crate::conversation_event::decode_conversation_envelope(line).map(Cow::Owned),
        }
    }

    /// [`LogFrames::envelope`], owned: moved out when `frame_use` says no reader
    /// follows.
    pub(crate) fn owned_envelope(
        &mut self,
        line: &str,
        frame_use: FrameUse,
    ) -> Result<ConversationEnvelope, ConversationEventError> {
        if frame_use == FrameUse::Last
            && let Some(index) = self.index(line)
            && let Some(decoded) = self.lines.get_mut(index)
            && decoded.len == line.len()
            && let Some(facts) = decoded.facts.take()
        {
            return facts.map(|facts| facts.envelope);
        }
        self.envelope(line).map(Cow::into_owned)
    }
}

#[cfg(test)]
#[path = "log_frames_tests.rs"]
mod tests;
