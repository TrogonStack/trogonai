use trogonai_harness_types::ToolName;

/// What the model is told when a preparation and a call have come apart.
pub(super) const STALE_PREPARATION: &str = "prepared file mutation no longer matches tool call";

/// What the model is told when no honest approval covers the write.
pub(super) const UNREPRESENTABLE_SCOPE: &str = "file mutation permission scope could not be represented safely";

/// The tool an equality disclosure spends the authority of.
///
/// Telling the model the file already holds what it asked for is telling it what
/// the file holds, which is a read.
pub(super) const DISCLOSING_TOOL: ToolName = ToolName::from_static("read_file");
