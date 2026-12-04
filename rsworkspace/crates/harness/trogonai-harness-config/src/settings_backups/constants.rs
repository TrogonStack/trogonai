pub(crate) const WRITE_CANNOT_FAIL: &str = "writing to a string cannot fail";

/// The digits a sequence number is written with.
pub(crate) const SEQUENCE_DIGITS: usize = 16;

/// What is fingerprinted when there is no settings file to fingerprint.
///
/// A missing file has to compare equal to itself and unequal to every file that
/// exists, so it is given a fingerprint of its own rather than a zeroed one.
pub(crate) const ABSENT_PRIMARY: &[u8] = b"absent settings primary";

/// How many bytes of chance go in a copy's name.
pub const NONCE_BYTES: usize = 16;
