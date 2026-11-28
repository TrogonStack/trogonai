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
mod tests {
    use super::*;

    #[test]
    fn text_that_fits_is_kept_whole_and_says_so() {
        let capped = Capped::new("read_file", 64);
        assert_eq!(capped.text(), "read_file");
        assert_eq!(capped.total_bytes(), 9);
        assert!(!capped.was_clipped());
    }

    #[test]
    fn a_clipped_value_still_reports_the_size_of_the_whole() {
        let capped = Capped::new(&"a".repeat(1400), 1200);
        assert_eq!(capped.text().len(), 1200);
        assert_eq!(capped.total_bytes(), 1400);
        assert_eq!(capped.dropped_bytes(), 200);
    }

    #[test]
    fn a_character_straddling_the_ceiling_is_left_out_rather_than_halved() {
        let capped = Capped::new("aé", 2);
        assert_eq!(
            capped.text(),
            "a",
            "a byte cap must not retain only the first byte of `é`"
        );
        assert_eq!(capped.total_bytes(), 3);
    }

    #[test]
    fn pieces_that_all_fit_come_out_as_the_text_they_spell() {
        let mut capping = Capping::to(64);
        capping.push("read");
        capping.push("_file");
        let capped = capping.finish();
        assert_eq!(capped.text(), "read_file");
        assert_eq!(capped.total_bytes(), 9);
        assert!(!capped.was_clipped());
    }

    #[test]
    fn the_ceiling_holds_across_pieces_while_the_count_keeps_going() {
        let mut capping = Capping::to(4);
        capping.push("abc");
        capping.push("de");
        capping.push("fgh");
        let capped = capping.finish();
        assert_eq!(capped.text(), "abcd");
        assert_eq!(capped.total_bytes(), 8);
        assert_eq!(capped.dropped_bytes(), 4);
    }

    #[test]
    fn a_piece_straddling_the_ceiling_is_left_out_rather_than_halved() {
        let mut capping = Capping::to(4);
        capping.push("abc");
        capping.push("\u{4e8c}xyz");
        let capped = capping.finish();
        assert_eq!(
            capped.text(),
            "abc",
            "a byte cap must keep every retained character complete"
        );
        assert_eq!(capped.total_bytes(), 9);
    }

    #[test]
    fn a_stream_that_said_nothing_is_kept_apart_from_one_clipped_to_nothing() {
        assert!(Capping::to(8).finish().is_empty());
        let mut refused = Capping::to(0);
        refused.push("something");
        assert!(!refused.finish().is_empty());
    }

    #[test]
    fn nothing_kept_is_not_the_same_as_nothing_to_keep() {
        assert!(Capped::empty().is_empty());
        let clipped_to_nothing = Capped::new("something", 0);
        assert!(clipped_to_nothing.text().is_empty());
        assert!(!clipped_to_nothing.is_empty());
    }
}
