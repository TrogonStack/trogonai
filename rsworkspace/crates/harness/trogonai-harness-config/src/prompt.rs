//! The prompt a session runs under.

use std::fmt;
use std::sync::Arc;

use trogonai_harness_types::{ContentHash, ContentHasher, ModelFamily, ModelId, ModelProfile, ProviderId};

mod constants;
pub use constants::{
    RESPONSE_LANGUAGE_CONTROL, RESPONSE_LANGUAGE_CORRECTION_CONTROL, RESPONSE_LANGUAGE_FAILURE_NOTICE,
};

/// The prompts a session may run under: one shared prompt, plus variants for
/// one model or one model family.
///
/// A policy holds no text a request can use directly. A turn gets its text
/// from [`PromptPolicy::for_route`], which picks the variant for the model it
/// is sent to, so code that builds a request cannot skip the choice, and a
/// session that switches models switches prompts with it.
#[derive(Clone)]
pub struct PromptPolicy {
    shared: ResolvedPrompt,
    variants: Arc<[(PromptScope, ResolvedPrompt)]>,
}

/// The system prompt one turn runs under, plus the guidance attached to its
/// user turn and the review a headless run's final answer is sent back for.
#[derive(Clone, PartialEq, Eq)]
pub struct ResolvedPrompt {
    system_prompt: Arc<str>,
    turn_guidance: Arc<str>,
    finish_review: Arc<str>,
}

/// Which models a prompt variant is for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PromptScope {
    /// One model, by its exact id.
    Model(ModelId),
    /// Every model of one family that has no variant of its own.
    Family(ModelFamily),
}

impl PromptPolicy {
    /// A policy that gives every model the same prompt.
    #[must_use]
    pub fn new(system_prompt: impl Into<Arc<str>>) -> Self {
        Self {
            shared: ResolvedPrompt {
                system_prompt: system_prompt.into(),
                turn_guidance: Arc::from(""),
                finish_review: Arc::from(""),
            },
            variants: Arc::from([]),
        }
    }

    /// The same policy, with guidance attached to every user turn.
    ///
    /// Separate from the system prompt because some models weigh the two very
    /// differently: an instruction they ignore at the top of the request, they
    /// follow when it sits beside the request it applies to.
    #[must_use]
    pub fn with_turn_guidance(mut self, turn_guidance: impl Into<Arc<str>>) -> Self {
        self.shared.turn_guidance = turn_guidance.into();
        self
    }

    /// The same policy, with `finish_review` as what a headless run reads
    /// when its final answer is sent back for a check; blank asks for none.
    #[must_use]
    pub fn with_finish_review(mut self, finish_review: impl Into<Arc<str>>) -> Self {
        self.shared.finish_review = finish_review.into();
        self
    }

    /// The same policy, with `variant`'s shared prompt used for the models
    /// `scope` names.
    ///
    /// A later variant for the same scope replaces an earlier one, and the
    /// variant's own variants are not carried over.
    #[must_use]
    pub fn with_variant(self, scope: PromptScope, variant: Self) -> Self {
        let mut variants: Vec<_> = self
            .variants
            .iter()
            .filter(|(existing, _)| *existing != scope)
            .cloned()
            .collect();
        variants.push((scope, variant.shared));
        Self {
            variants: variants.into(),
            ..self
        }
    }

    /// What a turn on `model`, reached through `provider`, runs under: the
    /// model's own variant, else its family's, else the shared prompt.
    ///
    /// The family is the one [`ModelProfile::for_route`] resolves.
    #[must_use]
    pub fn for_route(&self, provider: &ProviderId, model: &ModelId) -> ResolvedPrompt {
        let variant = |matches: &dyn Fn(&PromptScope) -> bool| {
            self.variants
                .iter()
                .find(|(scope, _)| matches(scope))
                .map(|(_, variant)| variant.clone())
        };
        variant(&|scope| matches!(scope, PromptScope::Model(id) if id == model))
            .or_else(|| {
                let family = ModelProfile::for_route(provider, model).family;
                variant(&|scope| *scope == PromptScope::Family(family))
            })
            .unwrap_or_else(|| self.shared.clone())
    }

    /// The prompt for a model that has no variant.
    ///
    /// For code with no model to ask about; a turn sent to a model uses
    /// [`PromptPolicy::for_route`].
    #[must_use]
    pub fn shared(&self) -> &ResolvedPrompt {
        &self.shared
    }
}

impl ResolvedPrompt {
    /// The guidance attached to the user turn; empty when there is none.
    #[must_use]
    pub fn turn_guidance(&self) -> &str {
        &self.turn_guidance
    }

    /// The system prompt.
    #[must_use]
    pub fn system_prompt(&self) -> &str {
        &self.system_prompt
    }

    /// What a headless run's final answer is sent back with, or `None` when
    /// this prompt asks for no review.
    #[must_use]
    pub fn finish_review(&self) -> Option<&str> {
        Some(&*self.finish_review).filter(|text| !text.is_empty())
    }

    /// A digest of the system prompt, turn guidance and finish review, which names the
    /// agent definition a turn ran under.
    ///
    /// Each text is length-prefixed, so moving words from one into the other
    /// changes the digest.
    #[must_use]
    pub fn digest(&self) -> ContentHash {
        let mut hasher = ContentHasher::new();
        for text in [&*self.system_prompt, &*self.turn_guidance, &*self.finish_review] {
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
            .field("shared", &self.shared)
            .field("variants", &self.variants)
            .finish()
    }
}

impl fmt::Debug for ResolvedPrompt {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ResolvedPrompt")
            .field("system_prompt", &self.system_prompt)
            .field("turn_guidance", &self.turn_guidance)
            .field("finish_review", &self.finish_review)
            .finish()
    }
}

#[cfg(test)]
mod tests;
