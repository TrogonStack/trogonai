pub(super) const WRITE_CANNOT_FAIL: &str = "writing to a string cannot fail";

/// The version this identity's shape is written under.
///
/// Part of the key, so a later change to which fields are written cannot make an
/// old answer cover a new question.
pub(super) const IDENTITY_VERSION: &[u8] = b"trogonai-permission-state-file-v1";

/// How much of a digest a person is shown.
pub(super) const DISPLAYED_DIGEST_BYTES: usize = 8;

/// The version an identity for a call that is not a file mutation is written
/// under.
pub(super) const CALL_IDENTITY_VERSION: &[u8] = b"trogonai-permission-state-v1";
