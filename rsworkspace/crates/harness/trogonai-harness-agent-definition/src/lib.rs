//! The agent definition the harness ships, part by part.
//!
//! A leaf crate, so a component that only serves the shipped text builds it
//! without the agent: [`trogonai_harness_agent::builtin_prompt`] re-exports
//! everything here.

mod constants;

pub use constants::{
    FINISH_REVIEW, IDENTITY_SECTION, INTERACTION_SECTION, MAX_DEFINITION_NAME_BYTES, SAFETY_SECTION,
    SOURCE_ROUTING_SECTION, TOOLS_AND_VERIFICATION_SECTION, TURN_GUIDANCE, WORKSPACE_SECTION,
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
    /// What a headless run is asked before its final answer stands; blank
    /// turns the review off.
    FinishReview,
}

impl DefinitionPart {
    /// Every part, system prompt sections first in the order they are joined.
    pub const ALL: [Self; 8] = [
        Self::Identity,
        Self::Workspace,
        Self::SourceRouting,
        Self::Interaction,
        Self::Safety,
        Self::ToolsAndVerification,
        Self::TurnGuidance,
        Self::FinishReview,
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
            Self::FinishReview => "finish-review",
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
            Self::FinishReview => FINISH_REVIEW,
        }
    }

    /// Whether this part joins the system prompt rather than riding a user
    /// turn or a review.
    #[must_use]
    pub const fn is_system_prompt_section(self) -> bool {
        !matches!(self, Self::TurnGuidance | Self::FinishReview)
    }
}

/// Whether `name` has the shape the `definitions` interface requires of a
/// part name: 1 to [`MAX_DEFINITION_NAME_BYTES`] bytes of lowercase ASCII
/// letters, digits, and dashes.
#[must_use]
pub fn is_definition_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_DEFINITION_NAME_BYTES
        && name
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
}

/// The shipped text of the part called `name`, or `None` for a name that is
/// no part.
#[must_use]
pub fn builtin_text(name: &str) -> Option<&'static str> {
    DefinitionPart::from_name(name).map(DefinitionPart::builtin)
}

#[cfg(test)]
mod tests;
