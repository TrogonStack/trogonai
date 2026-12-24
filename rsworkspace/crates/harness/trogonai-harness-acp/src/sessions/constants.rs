use crate::wire::SlashCommand;

/// The slash commands every session advertises: only the ones a prompt to
/// this server actually runs. The terminal app has more (`/undo`, `/model`,
/// ...), but here a prompt such as `/undo` would reach the model as plain
/// text, so offering it would promise a command that never runs.
pub const SLASH_COMMANDS: &[SlashCommand] = &[SlashCommand::new("compact", "Compact conversation history")];
