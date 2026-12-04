/// How many calls the ring holds.
pub const TRACE_CAPACITY: usize = 64;

/// The ceiling on a recorded tool name.
pub const MAX_NAME_BYTES: usize = 64;

/// The ceiling on recorded arguments.
pub const MAX_ARGUMENTS_BYTES: usize = 1200;

/// The ceiling on a recorded result.
pub const MAX_RESULT_BYTES: usize = 2000;
