pub(super) const MAX_FRONTMATTER_BYTES: usize = 64 * 1024;
pub(super) const MAX_RESOURCE_DEPTH: usize = 8;
pub(super) const PRIMARY_FILE: &str = "SKILL.md";

/// Hard ceiling on direct entries enumerated from one skills root directory.
pub const MAX_ROOT_ENTRIES_SCANNED: usize = 512;

/// Hard ceiling on total directory entries traversed across one directory load,
/// including rejected, malformed, non-skill, and symlinked entries.
pub const MAX_TOTAL_TRAVERSED_ENTRIES: usize = 2048;

/// Hard ceiling on retained diagnostics from one directory load.
pub const MAX_DIAGNOSTICS: usize = 64;
