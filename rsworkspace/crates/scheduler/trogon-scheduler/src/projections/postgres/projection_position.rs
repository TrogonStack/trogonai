use super::event_stream_identity::EventStreamIdentity;

/// How far the read model has folded, and which event stream it folded.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct ProjectionPosition {
    pub(super) sequence: u64,
    /// Absent until a rebuild has recorded it.
    pub(super) stream: Option<EventStreamIdentity>,
}

impl ProjectionPosition {
    /// Whether folding the events after this position completes the read model.
    /// Otherwise it has to be rebuilt from the first event.
    pub(super) fn resumes(self, stream: EventStreamIdentity, last_sequence: u64) -> bool {
        self.sequence > 0
            // Another stream's sequences say nothing about this one's events.
            && self.stream == Some(stream)
            && self.sequence <= last_sequence
    }
}

#[cfg(test)]
mod tests;
