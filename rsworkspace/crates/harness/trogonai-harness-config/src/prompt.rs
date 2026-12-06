//! The prompt a session runs under.

use std::fmt;
use std::sync::Arc;

use trogonai_harness_types::{ContentHash, ContentHasher};

mod constants;
pub use constants::{
    RESPONSE_LANGUAGE_CONTROL, RESPONSE_LANGUAGE_CORRECTION_CONTROL, RESPONSE_LANGUAGE_FAILURE_NOTICE,
};

/// Extra instructions that apply only to certain models.
///
/// A trait costs nothing here and lets the overlay carry its own data.
pub trait ModelPromptOverlay: Send + Sync {
    /// The instructions to add for `model`, if that model needs any.
    fn overlay_for(&self, model: &str) -> Option<&str>;
}

/// The system prompt a session runs under, plus any per-model overlay and the
/// guidance attached to each user turn.
#[derive(Clone)]
pub struct PromptPolicy {
    system_prompt: Arc<str>,
    overlay: Option<Arc<dyn ModelPromptOverlay>>,
    turn_guidance: Arc<str>,
}

impl PromptPolicy {
    /// A policy that gives every model the same prompt.
    #[must_use]
    pub fn new(system_prompt: impl Into<Arc<str>>) -> Self {
        Self {
            system_prompt: system_prompt.into(),
            overlay: None,
            turn_guidance: Arc::from(""),
        }
    }

    /// The same policy, with instructions that depend on the model.
    #[must_use]
    pub fn with_overlay(self, overlay: Arc<dyn ModelPromptOverlay>) -> Self {
        Self {
            overlay: Some(overlay),
            ..self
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

    /// The instructions to add for `model`, if this policy has any.
    #[must_use]
    pub fn model_prompt_overlay(&self, model: &str) -> Option<&str> {
        self.overlay.as_ref()?.overlay_for(model)
    }

    /// A digest of the system prompt and turn guidance, which names the
    /// agent definition a turn ran under.
    ///
    /// Each text is length-prefixed, so moving words from one into the other
    /// changes the digest. The per-model overlay is left out: it belongs to
    /// the model, not to the definition a host serves.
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
            .field("overlay", &self.overlay.is_some())
            .field("turn_guidance", &self.turn_guidance)
            .finish()
    }
}

#[cfg(test)]
mod tests;
