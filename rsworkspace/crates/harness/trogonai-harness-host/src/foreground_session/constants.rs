/// The byte a supervisor writes to its standard error once its session exists.
///
/// A control character rather than a word, because the parent is reading the
/// same pipe the target's complaints will come out of a moment later, and
/// anything printable would also be something a command could print.
pub const READY_BYTE: u8 = 0x1e;

/// The byte a parent writes to release a supervisor that has announced itself.
pub const RELEASE_BYTE: u8 = 0x06;
