//! Constants for the `ask::bridge` module.

use std::time::Duration;

pub(super) const ASK_ABANDONMENT_POLL_INTERVAL: Duration = Duration::from_millis(10);

pub(super) const STDIN_READ_CHUNK_BYTES: usize = 64 * 1024;

/// `RunDeps.image_snapshot_private_dir` is expected to be rooted here, so this is where the display path this module hands to [`SnapshotDirectory::new`] is built from.
pub(super) const TEMP_SNAPSHOT_PARENT_PATH: &str = "/tmp";

/// How long [`AskContext::initialize_session_stores`] waits for the lock a
/// held commit is published under, matching `trogonai-harness-acp`'s own
/// `native_sessions::HELD_COMMIT_WAIT` (the only other production caller of
/// [`start_writable_session`]/[`resume_for_external_prompt`] today).
pub(super) const HELD_COMMIT_WAIT: Duration = Duration::from_millis(2000);

/// The model a fresh or migrated session's settings fall back to when there
/// is no real settings seam to read from.
///
/// Mirrors `crate::session_seams::WorkspaceMigrationSettings`'s own
/// `DEFAULT_MODEL`, which [`AbsentMigrationSettings`] cannot reuse: that
/// seam's default is private to a module built around an already-open home
/// directory, and this stand-in has no home handle to open one from (see
/// [`AbsentMigrationSettings`]'s doc comment).
pub(super) const ABSENT_SESSION_DEFAULT_MODEL: &str = "anthropic/claude-opus-4.7";
