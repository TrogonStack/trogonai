/// How many diagnostics a notice spells out before it starts counting them.
///
/// A notice is read in a terminal beside the answer somebody actually asked
/// for, so it names the first few and says how many more there were. The rest
/// are in the trace log, which is what the notice points at.
pub const DIAGNOSTIC_NOTICE_ITEM_COUNT: usize = 4;

/// How many bytes of a path a diagnostic notice may spell out.
///
/// A path long enough to fill the notice would push out the sentence that says
/// what went wrong, so the path is encoded and cut here rather than quoted in
/// full.
pub const DIAGNOSTIC_PATH_MAX_BYTES: usize = 4 * 1024;

/// The name of the file a skill's instructions live in.
pub const SKILL_FILE_NAME: &str = "SKILL.md";

/// Whitespace a resource path is trimmed of before it is read.
pub(crate) const RESOURCE_TRIMMED: [char; 4] = [' ', '\t', '\r', '\n'];

/// The scope discovery records its refusals under.
pub(super) const TRACE_SCOPE: &str = "skills";
