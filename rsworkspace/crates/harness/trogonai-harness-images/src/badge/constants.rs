/// The largest image the runtime will take.
pub const MAX_IMAGE_BYTES: usize = 20 * 1024 * 1024;

/// What a person is told about an image that is over the limit.
pub const IMAGE_TOO_LARGE_NOTICE: &str = "image exceeds the 20 MiB limit";

/// What a person is told about an image that could not be found when a turn
/// was submitted.
pub const IMAGE_MISSING_NOTICE: &str = "image could not be found and was withheld from this turn";

/// What a person is told about an image whose bytes did not verify as the
/// image they were recorded as.
pub const IMAGE_CORRUPT_NOTICE: &str = "image could not be verified and was withheld from this turn";
