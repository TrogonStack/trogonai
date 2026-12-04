//! What to assume about a model the Vercel AI Gateway serves but does not describe.

use std::num::NonZeroU32;

use trogonai_harness_contracts::provider::ProviderOptions;
use trogonai_harness_types::config::ReasoningEffort;

use crate::capabilities::Capabilities;

mod constants;
use constants::MILLION_CONTEXT_MODELS;

/// What this route assumes about `model` before its catalog has answered.
#[must_use]
pub fn capabilities_for_model(model: &str) -> Capabilities {
    let recognized = Capabilities::for_model(model).with_context_window(context_window_size(model));
    if model.starts_with("xai/") {
        recognized.with_parallel_tool_calls(true)
    } else {
        recognized
    }
}

/// How much the runtime expects `model` to read, going by the family it belongs to.
///
/// A model outside every family this route recognizes gets no answer rather
/// than a guessed one, because a window that is wrong in the generous
/// direction is a turn that fails at the provider instead of compacting first.
#[must_use]
pub fn context_window_size(model: &str) -> Option<NonZeroU32> {
    let size: u32 = if model.starts_with("anthropic/") {
        if MILLION_CONTEXT_MODELS.contains(&model) {
            1_000_000
        } else {
            200_000
        }
    } else if model.starts_with("openai/") {
        if contains_ignore_ascii_case(model, "gpt-5") {
            256_000
        } else if ["o3", "o4", "o1"]
            .iter()
            .any(|family| contains_ignore_ascii_case(model, family))
        {
            200_000
        } else {
            128_000
        }
    } else if model.starts_with("xai/") {
        131_072
    } else if model.starts_with("google/") {
        1_000_000
    } else {
        return None;
    };
    NonZeroU32::new(size)
}

/// What a gateway turn should ask for, given a model and the caller's controls.
#[must_use]
pub fn resolve_gateway_provider_options(model: &str, effort: &ReasoningEffort, fast_mode: bool) -> ProviderOptions {
    capabilities_for_model(model).provider_options(effort, fast_mode)
}

fn contains_ignore_ascii_case(haystack: &str, needle: &str) -> bool {
    if needle.is_empty() {
        return true;
    }
    haystack
        .as_bytes()
        .windows(needle.len())
        .any(|window| window.eq_ignore_ascii_case(needle.as_bytes()))
}

#[cfg(test)]
mod tests;
