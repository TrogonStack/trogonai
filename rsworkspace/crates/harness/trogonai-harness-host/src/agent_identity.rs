//! The name the runtime gives itself in the environment of every command it runs.

use crate::process::Command;

/// An agent's name, as the variable a child process reads it from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct AgentIdentity {
    variable: &'static str,
    name: &'static str,
}

impl AgentIdentity {
    /// The runtime, announced the way development tools look for an agent.
    pub const TROGONAI: Self = Self {
        variable: "AI_AGENT",
        name: "trogonai-agent",
    };

    /// The environment variable the name travels in.
    #[must_use]
    pub const fn variable(self) -> &'static str {
        self.variable
    }

    /// The name itself.
    #[must_use]
    pub const fn name(self) -> &'static str {
        self.name
    }

    /// Makes `command`'s child see this name, whatever else it inherits.
    ///
    /// Only the command changes: the variables of the process starting it, and
    /// any map the command's environment was built from, are left alone.
    pub fn announce_to(self, command: &mut Command) {
        command.env.insert(self.variable.to_owned(), self.name.to_owned());
    }

    /// The shell statement that makes everything a shell runs afterward see
    /// this name.
    #[must_use]
    pub fn export_statement(self) -> String {
        format!("export {}={}; ", self.variable, self.name)
    }
}

#[cfg(test)]
mod tests;
