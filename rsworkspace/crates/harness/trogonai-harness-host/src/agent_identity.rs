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
mod tests {
    use std::collections::BTreeMap;

    use crate::process::ParentEnvironment;

    use super::*;

    #[test]
    fn trogonai_is_announced_as_ai_agent() {
        assert_eq!(AgentIdentity::TROGONAI.variable(), "AI_AGENT");
        assert_eq!(AgentIdentity::TROGONAI.name(), "trogonai-agent");
        assert_eq!(
            AgentIdentity::TROGONAI.export_statement(),
            "export AI_AGENT=trogonai-agent; "
        );
    }

    #[test]
    fn an_announced_name_replaces_another_agent_without_touching_the_rest() {
        let supplied = BTreeMap::from([
            ("AI_AGENT".to_owned(), "other-agent".to_owned()),
            ("TROGONAI_AGENT_FIXTURE".to_owned(), "retained".to_owned()),
        ]);
        let mut command = Command::new("env").with_only(supplied.clone());

        AgentIdentity::TROGONAI.announce_to(&mut command);

        assert_eq!(command.env.get("AI_AGENT").map(String::as_str), Some("trogonai-agent"));
        assert_eq!(
            command.env.get("TROGONAI_AGENT_FIXTURE").map(String::as_str),
            Some("retained")
        );
        assert_eq!(command.parent_environment, ParentEnvironment::Cleared);
        assert_eq!(supplied.get("AI_AGENT").map(String::as_str), Some("other-agent"));
    }

    #[test]
    fn an_announced_name_keeps_the_parent_environment_a_command_inherits() {
        let mut command = Command::new("env");

        AgentIdentity::TROGONAI.announce_to(&mut command);

        assert_eq!(command.parent_environment, ParentEnvironment::Kept);
        assert_eq!(command.env.len(), 1);
    }
}
