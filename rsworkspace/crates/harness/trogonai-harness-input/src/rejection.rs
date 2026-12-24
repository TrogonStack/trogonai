//! Telling someone their typing did not fit, once rather than per keystroke.

use crate::scalar::Owner;

/// Which field has already been told it is full.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct RejectionNotice {
    owner: Option<Owner>,
}

impl RejectionNotice {
    /// A notice nobody has been shown yet.
    #[must_use]
    pub const fn new() -> Self {
        Self { owner: None }
    }

    /// The field currently being told, if any.
    #[must_use]
    pub const fn owner(self) -> Option<Owner> {
        self.owner
    }

    /// Whether this rejection is worth showing.
    ///
    /// Answers `true` the first time a field is full, and again only after
    /// [`Self::clear`] or a rejection somewhere else.
    #[must_use]
    pub fn begin(&mut self, owner: Owner) -> bool {
        if self.owner == Some(owner) {
            return false;
        }
        self.owner = Some(owner);
        true
    }

    /// Ends the episode, so the next rejection is worth showing again.
    pub fn clear(&mut self) {
        self.owner = None;
    }
}

#[cfg(test)]
mod tests;
