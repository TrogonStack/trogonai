//! The system prompt shipped with the agent.
//!
//! The sections are separate constants rather than one string because they are
//! separately replaceable: a build that wants the runtime's safety rules under its own
//! identity needs the two apart. They are concatenated in a fixed order, and
//! the order is load-bearing. Identity comes before behavior so a model reading
//! top to bottom knows what it is before it is told what to do, and safety
//! comes before the verification rules so a refusal to touch a dirty worktree
//! is read as a constraint on the checks rather than an exception to them.

use trogonai_harness_config::PromptPolicy;

pub use crate::constants::{
    IDENTITY_SECTION, INTERACTION_SECTION, SAFETY_SECTION, SOURCE_ROUTING_SECTION, TOOLS_AND_VERIFICATION_SECTION,
    TURN_GUIDANCE, WORKSPACE_SECTION,
};

/// The prompt every model runs under, unless a build replaces it.
///
/// Assembled at runtime rather than by `++` at comptime, because a Rust `const` cannot
/// concatenate `&str`; the result is the same bytes, and [`policy`] builds it once.
#[must_use]
pub fn gateway_system_prompt() -> String {
    [
        IDENTITY_SECTION,
        WORKSPACE_SECTION,
        SOURCE_ROUTING_SECTION,
        INTERACTION_SECTION,
        SAFETY_SECTION,
        TOOLS_AND_VERIFICATION_SECTION,
    ]
    .concat()
}

/// The default prompt policy.
#[must_use]
pub fn policy() -> PromptPolicy {
    PromptPolicy::new(gateway_system_prompt()).with_turn_guidance(TURN_GUIDANCE)
}

#[cfg(test)]
mod tests;
