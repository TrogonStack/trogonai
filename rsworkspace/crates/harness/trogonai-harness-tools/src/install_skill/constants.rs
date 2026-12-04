/// What the model is told the tool is for.
pub(super) const INSTALL_SKILL_DESCRIPTION: &str = "Install a reusable skill from a supported source into trogonai managed skill storage. When to use: the user asks to install a skill or pastes a skills install command. When NOT to use: no installation is required, install packages, fetch unrelated repos, or modify project code.";

/// What a run with no managed root answers, whichever way it was asked.
pub(super) const UNAVAILABLE: &str = "Skill installation is unavailable in this runtime.";

/// The tool a failed pasted command is reported under.
pub(super) const CAPTURED_COMMAND_TOOL: &str = "terminal";
