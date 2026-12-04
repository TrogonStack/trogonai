//! Where unpredictable bytes come from.

/// A source of bytes nothing else can guess.
///
/// It is a host capability there and a trait here, so a test can pin the name a run produces
/// and a replay host can hand back what it recorded.
///
/// Filling is not fallible.
pub trait Entropy: Send + Sync {
    /// Fills the buffer with bytes nothing else can guess.
    fn fill(&self, bytes: &mut [u8]);
}
