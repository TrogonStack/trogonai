/// How many directories beyond the primary root a session may carry.
pub const MAX_ADDITIONAL_DIRECTORIES: usize = 16;

/// The longest path this layer will look at.
///
/// Nothing downstream depends on the number; it only decides which layer reports an absurd
/// path.
#[cfg(target_vendor = "apple")]
pub const MAX_PATH_BYTES: usize = 1024;

/// The longest path this layer will look at.
#[cfg(not(target_vendor = "apple"))]
pub const MAX_PATH_BYTES: usize = 4096;
