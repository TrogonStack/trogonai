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

pub use trogonai_harness_agent_definition::{
    DefinitionPart, FINISH_REVIEW, IDENTITY_SECTION, INTERACTION_SECTION, SAFETY_SECTION, SOURCE_ROUTING_SECTION,
    TOOLS_AND_VERIFICATION_SECTION, TURN_GUIDANCE, WORKSPACE_SECTION, builtin_text,
};

/// The text a session's agent runs under, one entry per [`DefinitionPart`].
///
/// Read once when the agent starts and not again, so a definition that
/// changes at its source cannot change an agent already running.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentDefinition {
    parts: [Arc<str>; DefinitionPart::ALL.len()],
    verbatim_identity: bool,
}

impl AgentDefinition {
    /// The definition the agent ships with.
    #[must_use]
    pub fn builtin() -> Self {
        Self {
            verbatim_identity: false,
            parts: DefinitionPart::ALL.map(|part| Arc::from(part.builtin())),
        }
    }

    /// A definition with every part blank: no system prompt and no turn
    /// guidance until a host serves some.
    #[must_use]
    pub fn empty() -> Self {
        Self {
            verbatim_identity: false,
            parts: DefinitionPart::ALL.map(|_| Arc::from("")),
        }
    }

    /// A complete host prompt, including its final whitespace. Turn guidance
    /// and review can still be supplied separately. Editing a system section
    /// switches back to the normal section join.
    #[must_use]
    pub fn verbatim_system_prompt(text: impl Into<Arc<str>>) -> Self {
        let mut definition = Self::empty().with_part(DefinitionPart::Identity, text);
        definition.verbatim_identity = true;
        definition
    }

    /// The same definition, with `text` in place of `part`.
    ///
    /// Blank text leaves the part out of the prompt it would join.
    #[must_use]
    pub fn with_part(mut self, part: DefinitionPart, text: impl Into<Arc<str>>) -> Self {
        if part.is_system_prompt_section() {
            self.verbatim_identity = false;
        }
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
        if self.verbatim_identity {
            return self.part(DefinitionPart::Identity).to_owned();
        }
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
            .with_finish_review(self.part(DefinitionPart::FinishReview).trim_end().to_owned())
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
