use std::time::Duration;

/// The guest's terminal service takes a command in one frame of at most 65535 bytes. wasmkernel's own shell wrapper,
/// which goes into the same frame, needs almost 1 KiB of it.
pub(crate) const MAX_COMMAND_BYTES: usize = 63 << 10;
/// One read of a command's output, and the most one output frame carries.
pub(crate) const OUTPUT_CHUNK_BYTES: usize = 64 << 10;
/// How often the host looks whether the guest has shut itself down.
pub(crate) const SANDBOX_CHECK_INTERVAL: Duration = Duration::from_millis(500);
/// Messages read but not yet started. Starting one never waits for the guest, so a full queue means the worker sends
/// without reading its replies.
pub(crate) const QUEUED_MESSAGES: usize = 64;
/// The limit of file operations and the doctor's command, which carry none of their own.
pub(crate) const DEFAULT_TIME_LIMIT: Duration = Duration::from_secs(60);
/// The zstd level wasmkernel uses for its own saves.
pub(crate) const SAVE_ZSTD_LEVEL: i32 = 3;
/// A kernel set lists a handful of files.
pub(crate) const MAX_SHA256SUMS_BYTES: u64 = 64 << 10;
/// The one sandbox of this process, and its owner.
pub(crate) const LEASE: &str = "lease";
pub(crate) const BACKEND: &str = "wasmkernel";
/// The names a wasmkernel kernel set gives its files.
pub(crate) const KERNEL_FILE: &str = "smp.wasm";
pub(crate) const IMAGE_FILE: &str = "alpine.erofs";
pub(crate) const SUMS_FILE: &str = "SHA256SUMS";
