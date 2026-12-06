//! The system prompt shipped with the agent, and the parts a host may replace.
//!
//! The sections are separate constants rather than one string because they are
//! separately replaceable: a host hands the guest its own text for any of them
//! through [`AgentDefinition`], and keeps the rest. They are joined in a fixed
//! order, and the order is load-bearing. Identity comes before behavior so a
//! model reading top to bottom knows what it is before it is told what to do,
//! and safety comes before the verification rules so a refusal to touch a
//! dirty worktree is read as a constraint on the checks rather than an
//! exception to them.

use std::sync::Arc;

use trogonai_harness_config::PromptPolicy;

pub use crate::constants::{
    IDENTITY_SECTION, INTERACTION_SECTION, SAFETY_SECTION, SOURCE_ROUTING_SECTION, TOOLS_AND_VERIFICATION_SECTION,
    TURN_GUIDANCE, WORKSPACE_SECTION,
};

/// A named part of the agent definition.
///
/// The name is what a host is asked for; the built-in text is what the agent
/// runs with when the host has nothing for that name.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DefinitionPart {
    /// Who the agent is and what it may reach.
    Identity,
    /// Inspecting before answering.
    Workspace,
    /// Which questions the checkout answers and which the network does.
    SourceRouting,
    /// How much to say, and when to ask.
    Interaction,
    /// What the agent may not do to the user's work.
    Safety,
    /// Choosing tools and proving changes.
    ToolsAndVerification,
    /// Guidance attached to every user turn rather than to the system prompt.
    TurnGuidance,
}

impl DefinitionPart {
    /// Every part, system prompt sections first in the order they are joined.
    pub const ALL: [Self; 7] = [
        Self::Identity,
        Self::Workspace,
        Self::SourceRouting,
        Self::Interaction,
        Self::Safety,
        Self::ToolsAndVerification,
        Self::TurnGuidance,
    ];

    /// The name a host serves this part under.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Identity => "identity",
            Self::Workspace => "workspace",
            Self::SourceRouting => "source-routing",
            Self::Interaction => "interaction",
            Self::Safety => "safety",
            Self::ToolsAndVerification => "tools-and-verification",
            Self::TurnGuidance => "turn-guidance",
        }
    }

    /// The part a host serves under `name`, if any.
    #[must_use]
    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|part| part.name() == name)
    }

    /// The text this part has in the definition the agent ships with.
    #[must_use]
    pub const fn builtin(self) -> &'static str {
        match self {
            Self::Identity => IDENTITY_SECTION,
            Self::Workspace => WORKSPACE_SECTION,
            Self::SourceRouting => SOURCE_ROUTING_SECTION,
            Self::Interaction => INTERACTION_SECTION,
            Self::Safety => SAFETY_SECTION,
            Self::ToolsAndVerification => TOOLS_AND_VERIFICATION_SECTION,
            Self::TurnGuidance => TURN_GUIDANCE,
        }
    }

    const fn is_system_prompt_section(self) -> bool {
        !matches!(self, Self::TurnGuidance)
    }
}

/// The text a session's agent runs under, one entry per [`DefinitionPart`].
///
/// Read once when the agent starts and not again, so a definition that
/// changes at its source cannot change an agent already running.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentDefinition {
    parts: [Arc<str>; DefinitionPart::ALL.len()],
}

impl AgentDefinition {
    /// The definition the agent ships with.
    #[must_use]
    pub fn builtin() -> Self {
        Self {
            parts: DefinitionPart::ALL.map(|part| Arc::from(part.builtin())),
        }
    }

    /// A definition with every part blank: no system prompt and no turn
    /// guidance until a host serves some.
    #[must_use]
    pub fn empty() -> Self {
        Self {
            parts: DefinitionPart::ALL.map(|_| Arc::from("")),
        }
    }

    /// The same definition, with `text` in place of `part`.
    ///
    /// Blank text leaves the part out of the prompt it would join.
    #[must_use]
    pub fn with_part(mut self, part: DefinitionPart, text: impl Into<Arc<str>>) -> Self {
        self.parts[part as usize] = text.into();
        self
    }

    fn part(&self, part: DefinitionPart) -> &str {
        &self.parts[part as usize]
    }

    /// The system prompt: every section, each on its own lines, in order.
    ///
    /// Trailing blank space is trimmed from each section and one newline
    /// joins them, so a section read from a file ending in a newline joins the
    /// same way the built-in ones do, and a blank section leaves no gap.
    #[must_use]
    pub fn system_prompt(&self) -> String {
        let sections: Vec<&str> = DefinitionPart::ALL
            .into_iter()
            .filter(|part| part.is_system_prompt_section())
            .map(|part| self.part(part).trim_end())
            .filter(|section| !section.is_empty())
            .collect();
        sections.join("\n")
    }

    /// The prompt policy this definition gives a session.
    #[must_use]
    pub fn policy(&self) -> PromptPolicy {
        PromptPolicy::new(self.system_prompt())
            .with_turn_guidance(self.part(DefinitionPart::TurnGuidance).trim_end().to_owned())
    }
}

/// The prompt every model runs under, unless a host replaces part of it.
#[must_use]
pub fn gateway_system_prompt() -> String {
    AgentDefinition::builtin().system_prompt()
}

/// The default prompt policy.
#[must_use]
pub fn policy() -> PromptPolicy {
    AgentDefinition::builtin().policy()
}

#[cfg(test)]
mod tests;
