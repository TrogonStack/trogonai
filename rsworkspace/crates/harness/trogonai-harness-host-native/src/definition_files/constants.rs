/// The longest part name the `definitions` interface accepts.
pub const MAX_DEFINITION_NAME_BYTES: usize = 64;

/// The largest part a source may serve: far above any prompt section, far
/// below anything that would strain a guest's memory.
pub const MAX_DEFINITION_BYTES: usize = 256 * 1024;
