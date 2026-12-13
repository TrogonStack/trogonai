//! Which tool names run commands.
//!
//! Approval, review, admission, history projection, ACP presentation and the readers of recorded
//! calls all have to know whether a call came from a tool that runs commands. They ask here
//! instead of matching a literal name each, so a command tool is registered once and a reader
//! cannot miss one: a tool that runs commands under a name this module does not know would
//! skip the shell's approval and review handling.

/// The tool the model runs commands through.
pub const SHELL_TOOL_NAME: &str = "shell";

/// The tool the model runs interactive programs through: a TTY, typed input, and control over
/// which shell and startup files a run uses. It shares `shell`'s sessions and runtime; only the
/// fields it accepts differ.
pub const SHELL_SESSION_TOOL_NAME: &str = "shell_session";

/// The terminal tool `shell` replaced. It cannot be called today, but recorded sessions still
/// name it, and its `exec` action ran a command.
pub const LEGACY_TERMINAL_TOOL_NAME: &str = "terminal";

/// The command tool before `terminal`. It cannot be called today; recorded sessions may still
/// name it, and every call to it ran a command.
pub const LEGACY_RUN_COMMAND_TOOL_NAME: &str = "run_command";

/// A tool that runs commands, known by its name.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CommandTool {
    /// `shell`: `run`, `interact` and `stop` on managed shell sessions.
    Shell,
    /// `shell_session`: `shell`'s actions plus the interactive fields (`tty`, `chars`, `shell`,
    /// `reload` and `profile`).
    ShellSession,
    /// `terminal`, the legacy tool whose `exec` action ran a command.
    LegacyTerminal,
    /// `run_command`, the legacy tool every call of which ran a command.
    LegacyRunCommand,
}

impl CommandTool {
    /// Every command tool, the current ones first.
    pub const ALL: [Self; 4] = [
        Self::Shell,
        Self::ShellSession,
        Self::LegacyTerminal,
        Self::LegacyRunCommand,
    ];

    /// The name the tool is called by.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Shell => SHELL_TOOL_NAME,
            Self::ShellSession => SHELL_SESSION_TOOL_NAME,
            Self::LegacyTerminal => LEGACY_TERMINAL_TOOL_NAME,
            Self::LegacyRunCommand => LEGACY_RUN_COMMAND_TOOL_NAME,
        }
    }

    /// The command tool called `name`, when it is one.
    #[must_use]
    pub fn of(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|tool| tool.name() == name)
    }

    /// Whether this is one of the shell tools: the current tools whose calls take an `action`
    /// of `run`, `interact` or `stop` and answer with a shell session snapshot.
    #[must_use]
    pub const fn is_shell(self) -> bool {
        matches!(self, Self::Shell | Self::ShellSession)
    }

    /// Whether the tool takes its arguments through the terminal executor: a shell tool, or the
    /// legacy `terminal` whose calls are projected onto `shell`.
    #[must_use]
    pub const fn is_terminal_executor(self) -> bool {
        matches!(self, Self::Shell | Self::ShellSession | Self::LegacyTerminal)
    }

    /// The names of the shell tools, see [`Self::is_shell`].
    pub fn shell_names() -> impl Iterator<Item = &'static str> {
        Self::ALL.into_iter().filter(|tool| tool.is_shell()).map(Self::name)
    }
}

/// Whether `name` is a tool that runs commands, current or legacy.
#[must_use]
pub fn is_command_tool(name: &str) -> bool {
    CommandTool::of(name).is_some()
}

/// Whether `name` is one of the shell tools, see [`CommandTool::is_shell`].
#[must_use]
pub fn is_shell_tool(name: &str) -> bool {
    CommandTool::of(name).is_some_and(CommandTool::is_shell)
}

/// Whether `name` takes its arguments through the terminal executor, see
/// [`CommandTool::is_terminal_executor`].
#[must_use]
pub fn is_terminal_executor_tool(name: &str) -> bool {
    CommandTool::of(name).is_some_and(CommandTool::is_terminal_executor)
}

#[cfg(test)]
mod tests;
