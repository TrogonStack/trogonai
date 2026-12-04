//! Limits for staged mutations.

/// The most staged changes one host retains at once.
pub const MAX_RETAINED_MUTATIONS: usize = 16;

/// The most bytes a staged change may replace or write.
///
/// The native preparation's bound, so a component is refused exactly where a
/// native tool would be, and in the preparation's own words.
pub const MAX_MUTATION_CONTENT_BYTES: usize = trogonai_harness_tooling::MAX_CONTENT_BYTES;
