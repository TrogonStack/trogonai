/// How much a replay may print before its command starts, past which the
/// oldest of it is forgotten. Only the marker is looked for in it.
pub(super) const MAX_HELD_BYTES: usize = 64 * 1024;
