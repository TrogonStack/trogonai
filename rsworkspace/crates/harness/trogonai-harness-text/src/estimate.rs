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
mod tests;
