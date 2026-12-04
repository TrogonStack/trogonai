use crate::wire::SlashCommand;

/// The fixed list of slash commands every session advertises.
pub const SLASH_COMMANDS: &[SlashCommand] = &[
    SlashCommand::new("compact", "Compact conversation history"),
    SlashCommand::new("undo", "Undo last file change"),
    SlashCommand::new("changes", "Show file changes in this session"),
    SlashCommand::new("review", "Toggle post-edit review"),
    SlashCommand::new("clear", "Clear the screen"),
    SlashCommand::new("reset", "Reset session"),
    SlashCommand::new("help", "Show available commands"),
    SlashCommand::new("status", "Show current status"),
    SlashCommand::new("model", "Switch model").with_hint("model name"),
    SlashCommand::new("permissions", "Show permission settings"),
    SlashCommand::new("allowlist", "Manage persistent allow rules").with_hint("add command \"git *\""),
    SlashCommand::new("rules", "Show active rules"),
    SlashCommand::new("settings", "Show settings"),
    SlashCommand::new("credits", "Show credit balance"),
    SlashCommand::new("mcp", "Show MCP server status"),
    SlashCommand::new("skills", "Show installed skills"),
    SlashCommand::new("fast", "Toggle fast mode for supported models"),
];
