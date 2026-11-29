/// The tool name a call that spends command authority is judged under.
///
/// A shell call made through a tool with several actions is the same authority as a call to the
/// shell tool itself, and a rule a person wrote about running commands has to cover both.
pub const RUN_COMMAND_TOOL: &str = "run_command";
