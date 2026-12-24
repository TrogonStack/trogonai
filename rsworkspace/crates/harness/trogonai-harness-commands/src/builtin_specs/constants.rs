use super::OptionDoc;

/// The flag every command that can speak JSON documents the same way.
pub const JSON_OPTION: OptionDoc = OptionDoc::new("--json", "Emit machine-readable JSON instead of text");
