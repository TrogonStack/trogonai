/// What the staged file is called while it is being written.
///
/// The unguessable half is what keeps two applies running at once from meeting
/// on one name, and what keeps anything watching the directory from arranging to
/// be there first.
pub(super) const STAGE_PREFIX: &str = ".trogonai-stage-";

/// How much is handed to the host at a time.
///
/// Small enough that a cancelled turn stops writing promptly, large enough that
/// a four megabyte file is not sixty-four thousand calls.
pub(super) const STAGE_CHUNK_BYTES: usize = 64 * 1024;
