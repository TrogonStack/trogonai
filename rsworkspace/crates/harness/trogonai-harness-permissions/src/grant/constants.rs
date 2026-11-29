/// Permissions whose targets are compared literally rather than as globs.
///
/// A command is not a path, and the glob metacharacters in `printf '*?'` are
/// part of what the user approved. Matching it as a pattern would let one
/// approval cover commands the user never saw.
pub(super) const LITERAL_TARGET_PERMISSIONS: [&str; 1] = ["bash"];
