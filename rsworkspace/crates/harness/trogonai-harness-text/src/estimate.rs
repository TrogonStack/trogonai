//! Chunk-boundary-invariant token estimation.

use trogonai_harness_types::TokenCount;

use crate::ascii;

/// Estimates tokens over text arriving in arbitrary pieces.
///
/// The invariant that matters is that the answer cannot depend on how the
/// transport split the stream. A word straddling two chunks is one word, so a
/// partial span is carried rather than settled, and only whitespace settles it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct StreamingEstimator {
    settled: u64,
    span_bytes: u64,
}

impl StreamingEstimator {
    /// A fresh estimator.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            settled: 0,
            span_bytes: 0,
        }
    }

    /// Folds in the next piece of text.
    pub fn consume(&mut self, text: &str) {
        self.consume_bytes(text.as_bytes());
    }

    /// Folds in the next piece of a byte stream, which may end mid-character.
    pub fn consume_bytes(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            if ascii::is_whitespace(byte) {
                self.finish_span();
            } else {
                self.span_bytes = self.span_bytes.saturating_add(1);
            }
        }
    }

    /// The estimate so far, including the span still in progress.
    #[must_use]
    pub fn estimate(&self) -> TokenCount {
        TokenCount::Estimated(self.settled.saturating_add(Self::span_tokens(self.span_bytes)))
    }

    fn finish_span(&mut self) {
        self.settled = self.settled.saturating_add(Self::span_tokens(self.span_bytes));
        self.span_bytes = 0;
    }

    const fn span_tokens(span_bytes: u64) -> u64 {
        span_bytes.div_ceil(4)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_estimate_survives_every_split_point() {
        let text = "split \u{4f60}\u{597d} inside words";

        let mut whole = StreamingEstimator::new();
        whole.consume(text);
        let expected = whole.estimate();

        for split in 0..=text.len() {
            let mut fragmented = StreamingEstimator::new();
            fragmented.consume_bytes(&text.as_bytes()[..split]);
            fragmented.consume_bytes(&text.as_bytes()[split..]);
            assert_eq!(fragmented.estimate(), expected, "split at {split}");
        }
    }

    #[test]
    fn an_estimate_never_claims_to_be_exact() {
        let mut estimator = StreamingEstimator::new();
        estimator.consume("four");
        assert_eq!(estimator.estimate(), TokenCount::Estimated(1));
        assert!(!estimator.estimate().is_exact());
    }

    #[test]
    fn a_partial_span_still_counts_as_a_token() {
        let mut estimator = StreamingEstimator::new();
        estimator.consume("a");
        assert_eq!(estimator.estimate(), TokenCount::Estimated(1));
    }
}
