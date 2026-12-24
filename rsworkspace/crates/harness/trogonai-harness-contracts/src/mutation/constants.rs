/// The largest proof the runtime will carry for one mutation.
pub const MAX_FILE_TARGET_PROOF_BYTES: usize = 32 * 1024;

/// The largest external directory name an approval prompt will show.
///
/// An approval that reaches outside the workspace names the directory it
/// reaches into, and that name is rendered to a terminal. The ceiling is on the
/// escaped text rather than on the path, because escaping is what decides how
/// wide it prints.
pub const MAX_EXTERNAL_SCOPE_TAIL_BYTES: usize = 4 * 1024;

/// The longest path the contract will accept.
pub(super) const MAX_PATH_BYTES: usize = 4096;
