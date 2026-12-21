/// Most frontmatter a reader will look at before giving up on a file.
pub const MAX_FRONTMATTER_BYTES: usize = 64 * 1024;

/// Longest skill name a file may declare.
pub const MAX_NAME_BYTES: usize = 256;

/// Longest description a file may declare, measured after block decoding.
pub const MAX_DESCRIPTION_BYTES: usize = 4 * 1024;
