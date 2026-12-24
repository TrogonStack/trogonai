use super::ArgCompletionCommand;

/// The commands with list-completed arguments, in the order they are tried.
pub(super) const ARG_COMPLETION_COMMANDS: [ArgCompletionCommand; 8] = [
    ArgCompletionCommand::Sandbox,
    ArgCompletionCommand::Statusline,
    ArgCompletionCommand::Notifications,
    ArgCompletionCommand::Permissions,
    ArgCompletionCommand::Appearance,
    ArgCompletionCommand::Input,
    ArgCompletionCommand::Maxxing,
    ArgCompletionCommand::Workspace,
];

/// The blanks that may separate a command from its arguments.
pub(super) const BLANKS: [char; 2] = [' ', '\t'];

/// What `/allowlist ` alone completes to.
pub(super) const ALLOWLIST_ACTIONS: &[&str] = &[
    "/allowlist view",
    "/allowlist add",
    "/allowlist remove",
    "/allowlist reset",
    "/allowlist local",
    "/allowlist user",
];

/// What `/allowlist view ` completes to.
pub(super) const ALLOWLIST_VIEWS: &[&str] = &[
    "/allowlist view effective",
    "/allowlist view local",
    "/allowlist view user",
];
