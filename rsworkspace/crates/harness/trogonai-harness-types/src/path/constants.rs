/// The longest chain of path components a resolved target may have.
///
/// A cap rather than a limit the platform happens to impose: the proof carried
/// past a permission decision is charged against a byte budget, and a path with
/// no bound on its component count has no bound on that charge either.
pub const MAX_FILE_TARGET_COMPONENTS: usize = 256;
