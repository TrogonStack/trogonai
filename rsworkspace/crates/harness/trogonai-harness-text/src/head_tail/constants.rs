/// A clipped text gives `1 / HEAD_SHARE` of its room to how it began and the
/// rest to how it ended.
///
/// The end carries the verdict more often than the start: a test runner's
/// summary, the error that stopped a build, the last value a script printed.
pub const HEAD_SHARE: usize = 3;
