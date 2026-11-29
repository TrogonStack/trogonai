//! The prompt a session runs under.

use std::fmt;
use std::sync::Arc;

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

/// The system prompt a session runs under, plus any per-model overlay.
#[derive(Clone)]
pub struct PromptPolicy {
    system_prompt: Arc<str>,
    overlay: Option<Arc<dyn ModelPromptOverlay>>,
}

impl PromptPolicy {
    /// A policy that gives every model the same prompt.
    #[must_use]
    pub fn new(system_prompt: impl Into<Arc<str>>) -> Self {
        Self {
            system_prompt: system_prompt.into(),
            overlay: None,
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
}

impl fmt::Debug for PromptPolicy {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("PromptPolicy")
            .field("system_prompt", &self.system_prompt)
            .field("overlay", &self.overlay.is_some())
            .finish()
    }
}

#[cfg(test)]
mod tests;
