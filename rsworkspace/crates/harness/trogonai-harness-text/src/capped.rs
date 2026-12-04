//! Text kept under a ceiling, which remembers how much there was.

use crate::boundary::prefix_by_bytes;

/// A prefix of some text, with the size of the whole.
///
/// A diagnostic buffer holds the first so many bytes of something that may be far larger.
/// Storing only the prefix loses the one fact a reader needs to interpret it, which is whether
/// it is the whole thing.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Capped {
    kept: String,
    total_bytes: usize,
}

impl Capped {
    /// Keeps as much of `text` as fits, without splitting a character.
    ///
    #[must_use]
    pub fn new(text: &str, max_bytes: usize) -> Self {
        Self {
            kept: prefix_by_bytes(text, max_bytes).to_owned(),
            total_bytes: text.len(),
        }
    }

    /// Nothing kept and nothing to keep.
    #[must_use]
    pub fn empty() -> Self {
        Self::default()
    }

    /// The part that was kept.
    #[must_use]
    pub fn text(&self) -> &str {
        &self.kept
    }

    /// How large the whole text was.
    #[must_use]
    pub const fn total_bytes(&self) -> usize {
        self.total_bytes
    }

    /// How much was left out.
    #[must_use]
    pub const fn dropped_bytes(&self) -> usize {
        self.total_bytes - self.kept.len()
    }

    /// Whether the ceiling took anything.
    #[must_use]
    pub const fn was_clipped(&self) -> bool {
        self.dropped_bytes() > 0
    }

    /// Whether there was nothing to keep.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.total_bytes == 0
    }
}

/// A [`Capped`] being filled a piece at a time.
///
/// A streamed answer arrives in chunks, so the ceiling has to hold across all
/// of them while the size of the whole keeps counting past it. Collecting the
/// whole answer and capping it afterwards would defeat the ceiling, which is
/// there so that an answer nobody bounded is never held whole.
#[derive(Debug, Clone)]
pub struct Capping {
    kept: String,
    total_bytes: usize,
    max_bytes: usize,
}

impl Capping {
    /// Starts keeping text up to `max_bytes`.
    #[must_use]
    pub const fn to(max_bytes: usize) -> Self {
        Self {
            kept: String::new(),
            total_bytes: 0,
            max_bytes,
        }
    }

    /// Counts `text` and keeps whatever still fits, without splitting a
    /// character.
    pub fn push(&mut self, text: &str) {
        self.total_bytes = self.total_bytes.saturating_add(text.len());
        let room = self.max_bytes.saturating_sub(self.kept.len());
        self.kept.push_str(prefix_by_bytes(text, room));
    }

    /// What was kept, and how much there was.
    #[must_use]
    pub fn finish(self) -> Capped {
        Capped {
            kept: self.kept,
            total_bytes: self.total_bytes,
        }
    }
}

#[cfg(test)]
mod tests;
