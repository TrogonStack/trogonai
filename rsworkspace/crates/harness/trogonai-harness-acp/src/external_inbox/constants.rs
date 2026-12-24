//! Module constants.

/// How many times one registration asks the store before an undecided
/// answer becomes the caller's error.
pub(super) const REGISTER_ATTEMPTS: usize = 3;
