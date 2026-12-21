/// The largest one SSE event may be. `response.completed` repeats every
/// output item of the turn, encrypted reasoning and whole tool arguments
/// included, so it is far larger than any chat-completions chunk.
pub(super) const MAX_EVENT_BYTES: usize = 32 * 1024 * 1024;

/// The largest whole stream one turn may carry.
pub(super) const MAX_STREAM_BYTES: usize = 64 * 1024 * 1024;
