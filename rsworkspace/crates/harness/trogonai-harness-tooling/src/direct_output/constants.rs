/// How much unbroken output is handed to a watcher without waiting for a
/// newline.
///
/// Here the reader picks its own page size and this is only the threshold.
pub const CHUNK_EMIT_THRESHOLD_BYTES: usize = 4096;
