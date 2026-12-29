/// Wire version for grant rows and the revoked marker.
pub(super) const RECORD_VERSION: u8 = 1;

/// `[version][digest][expires_at_ms BE]`.
pub(super) const GRANT_BYTES: usize = 1 + 32 + 8;

/// Versioned revoked marker. Distinct from any grant encoding.
pub(super) const REVOKED: &[u8] = &[RECORD_VERSION, b'R'];
