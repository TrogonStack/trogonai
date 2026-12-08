//! The prompt a session runs under.

use std::fmt;
use std::sync::Arc;

use trogonai_harness_types::{ContentHash, ContentHasher};

mod constants;
pub use constants::{
    RESPONSE_LANGUAGE_CONTROL, RESPONSE_LANGUAGE_CORRECTION_CONTROL, RESPONSE_LANGUAGE_FAILURE_NOTICE,
};

/// The system prompt a session runs under, plus the guidance attached to each
/// user turn.
#[derive(Clone)]
pub struct PromptPolicy {
    system_prompt: Arc<str>,
    turn_guidance: Arc<str>,
}

impl PromptPolicy {
    /// A policy that gives every model the same prompt.
    #[must_use]
    pub fn new(system_prompt: impl Into<Arc<str>>) -> Self {
        Self {
            system_prompt: system_prompt.into(),
            turn_guidance: Arc::from(""),
        }
    }

    /// The same policy, with guidance attached to every user turn.
    ///
    /// Separate from the system prompt because some models weigh the two very
    /// differently: an instruction they ignore at the top of the request, they
    /// follow when it sits beside the request it applies to.
    #[must_use]
    pub fn with_turn_guidance(self, turn_guidance: impl Into<Arc<str>>) -> Self {
        Self {
            turn_guidance: turn_guidance.into(),
            ..self
        }
    }

    /// The guidance attached to every user turn; empty when there is none.
    #[must_use]
    pub fn turn_guidance(&self) -> &str {
        &self.turn_guidance
    }

    /// The prompt every model runs under.
    #[must_use]
    pub fn system_prompt(&self) -> &str {
        &self.system_prompt
    }

    /// A digest of the system prompt and turn guidance, which names the
    /// agent definition a turn ran under.
    ///
    /// Each text is length-prefixed, so moving words from one into the other
    /// changes the digest.
    #[must_use]
    pub fn digest(&self) -> ContentHash {
        let mut hasher = ContentHasher::new();
        for text in [&*self.system_prompt, &*self.turn_guidance] {
            hasher.update(&(text.len() as u64).to_be_bytes());
            hasher.update(text.as_bytes());
        }
        hasher.finish()
    }
}

impl fmt::Debug for PromptPolicy {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("PromptPolicy")
            .field("system_prompt", &self.system_prompt)
            .field("turn_guidance", &self.turn_guidance)
            .finish()
    }
}

#[cfg(test)]
mod tests;
