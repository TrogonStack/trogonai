/// How many bytes of a child's standard error are kept from the start of the
/// stream.
pub const STDERR_HEAD_CAPACITY: usize = 1024;

/// How many bytes of a child's standard error are kept from the end of the
/// stream.
pub const STDERR_TAIL_CAPACITY: usize = 3072;
