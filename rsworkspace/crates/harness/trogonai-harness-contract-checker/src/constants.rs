/// The most bytes of output kept while a check runs.
pub(crate) const KEPT_BYTES: usize = 64 * 1024;

/// The most lines a report keeps.
pub(crate) const KEPT_LINES: usize = 60;

/// How many of [`KEPT_LINES`] go to how the output began, in the same share
/// the byte window keeps; the rest go to how it ended, which is where a test
/// suite prints its verdict.
pub(crate) const KEPT_HEAD_LINES: usize = KEPT_LINES / trogonai_harness_text::HEAD_SHARE;

/// The largest single read asked of the host; it caps reads lower anyway.
#[cfg(target_arch = "wasm32")]
pub(crate) const READ_CHUNK: u32 = 1024 * 1024;

/// The most names read from one directory. A protected tree with a directory
/// larger than this is refused rather than half-protected.
#[cfg(target_arch = "wasm32")]
pub(crate) const MAX_DIRECTORY_ENTRIES: u32 = 4096;

/// The most files one contract may protect.
#[cfg(target_arch = "wasm32")]
pub(crate) const MAX_PROTECTED_FILES: usize = 10_000;

/// How deep a protected tree is walked.
#[cfg(target_arch = "wasm32")]
pub(crate) const MAX_DEPTH: usize = 64;

/// What a protected symbolic link digests to.
///
/// The link is not followed: its target may lie outside the workspace, and a
/// file swapped for a link is a change whatever the link points at.
#[cfg(target_arch = "wasm32")]
pub(crate) const SYMLINK_MARKER: &[u8] = b"\0trogonai-contract-symlink";
