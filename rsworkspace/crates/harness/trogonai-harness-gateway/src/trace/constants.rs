/// How many calls the ring holds.
pub const TRACE_CAPACITY: usize = 32;

/// How many per-turn model-call summaries a session remembers.
pub const TURN_ROLLUP_CAPACITY: usize = 16;

/// The ceiling on a recorded model name.
pub const MAX_MODEL_BYTES: usize = 64;

/// The ceiling on a recorded failure name.
pub const MAX_FAILURE_BYTES: usize = 48;

/// The ceiling on a recorded stop reason.
pub const MAX_STOP_REASON_BYTES: usize = 48;

/// The ceiling on a recorded schema diagnostic.
pub const MAX_SCHEMA_DIAGNOSTIC_BYTES: usize = 160;

/// The ceiling on a recorded request shape.
pub const MAX_REQUEST_SHAPE_BYTES: usize = 512;
