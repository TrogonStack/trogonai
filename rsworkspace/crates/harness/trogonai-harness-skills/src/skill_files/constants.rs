/// How many of a skill's files are named when it loads.
///
/// Enough for any skill laid out as the format suggests (a handful of
/// references, scripts and assets); a skill past it still gets its directory,
/// so nothing becomes unreachable, only unlisted.
pub const MAX_LISTED_SKILL_FILES: usize = 50;

/// How many bytes of file names one listing may spend.
///
/// The count alone does not bound the text: fifty deep paths are kilobytes the
/// model reads on every load of the skill.
pub const MAX_LISTED_SKILL_FILE_BYTES: usize = 2048;

/// How many directory entries one listing may look at before it stops.
///
/// Bounds the I/O a load spends on a skill that vendors a large tree, such as
/// a `node_modules`, which would otherwise be walked in full on every load.
pub const MAX_VISITED_SKILL_ENTRIES: usize = 512;

/// Directory names a listing does not descend into.
///
/// These hold a skill's dependencies or build output, not files its text
/// names; listing them would spend the caps on vendor files. Hidden
/// directories such as `.venv` are already skipped.
pub const VENDORED_DIRECTORIES: [&str; 3] = ["node_modules", "__pycache__", "venv"];
