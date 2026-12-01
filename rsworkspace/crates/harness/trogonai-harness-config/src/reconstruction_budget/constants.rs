use crate::EMERGENCY_CEILING_BYTES;

/// How many distinct rule files a bounded reconstruction may consider.
pub const RECONSTRUCTION_CANDIDATE_LIMIT: usize = 128;

/// How many bytes of validation and prefix reads a bounded reconstruction may
/// charge before it refuses more work.
pub const RECONSTRUCTION_READ_LIMIT: usize = EMERGENCY_CEILING_BYTES;
