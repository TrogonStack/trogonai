use super::ToolRisk;

/// What a `read_tool_result` call risks.
///
/// Both predicates name read-only, so one risk constant makes the meaningless
/// read-only-but-irreversible pair unrepresentable.
pub const READ_TOOL_RESULT_RISK: ToolRisk = ToolRisk::ReadOnly;

/// What [`normalize_admitted_handle`] says when a copied handle trims to nothing.
pub const EMPTY_HANDLE: &str = r#"read_tool_result field "handle" must not be empty"#;
