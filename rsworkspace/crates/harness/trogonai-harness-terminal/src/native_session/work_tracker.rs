//! What a native session tells about whether there is live work.

/// Reports on a session's live work, so whatever is watching it knows when
/// it may stop watching.
pub trait WorkTracker {
    /// Reports whether the session has live work.
    fn update(&self, live: bool);
}

#[cfg(test)]
pub(crate) mod tests;
