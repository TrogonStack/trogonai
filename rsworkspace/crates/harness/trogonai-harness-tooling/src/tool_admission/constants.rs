use trogonai_harness_types::ToolName;

/// The tool name a call that spends command authority is judged under.
///
/// A shell call made through a tool with several actions is the same authority as a call to the
/// shell tool itself, and a rule a person wrote about running commands has to cover both.
pub const RUN_COMMAND_TOOL: &str = "run_command";

/// [`RUN_COMMAND_TOOL`] as the name the rules are read under.
pub(super) static RUN_COMMAND_TOOL_NAME: ToolName = ToolName::from_static(RUN_COMMAND_TOOL);
