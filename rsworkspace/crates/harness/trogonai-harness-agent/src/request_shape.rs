//! Which controls a request may ask for, and how much it may ask the model to
//! write.
//!
//! Both questions are answered against what the gateway said the model can do,
//! and both fail closed. A control the model does not expose makes the provider
//! refuse the whole request rather than the one field, so it is never sent.

use std::num::NonZeroU32;
use trogonai_harness_gateway::Capabilities;
use trogonai_harness_types::ReasoningEffort;

/// Whether a request needs the model's real capabilities before it can be sent.
///
/// A request that asks for nothing unusual can go out against local guesses. One
/// that carries images, names a thinking depth, or asks for the fast variant
/// cannot: the runtime has to know the model offers those before asking for them.
#[must_use]
pub fn requires_resolved_request_capabilities(
    has_images: bool,
    effort: &ReasoningEffort,
    fast_mode: bool,
    available: &Capabilities,
) -> bool {
    has_images
        || (!effort.is_default() && !available.reasoning().allows(effort))
        || (fast_mode && !available.features().fast_mode)
}

use crate::constants::{FULL_WINDOW_OUTPUT_DIVISOR, FULL_WINDOW_OUTPUT_TOKENS};

/// How many tokens one model call asks the model to write, and therefore how
/// many it reserves out of the context window.
///
/// Every request and every input budget reads the same value, so the cap a
/// request sends is exactly the room its prompt left.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutputBudget {
    /// Nothing is asked for and nothing is reserved: the catalog named no
    /// output limit, or the window is too small to bound one.
    Unset,
    /// The catalog's own limit, which already leaves room in the window.
    Advertised(NonZeroU32),
    /// The catalog's limit filled the window, so it describes the model's
    /// ceiling rather than a limit. Omitting it lets some providers stop a
    /// reply after a few thousand tokens, and sending it leaves no room for
    /// input, so a bounded share of the window is asked for instead.
    FullWindowBounded(NonZeroU32),
}

impl OutputBudget {
    /// The budget `capabilities` allow.
    #[must_use]
    pub fn of(capabilities: &Capabilities) -> Self {
        let Some(advertised) = capabilities.max_output_tokens() else {
            return Self::Unset;
        };
        let Some(window) = capabilities.context_window() else {
            return Self::Advertised(advertised);
        };
        if advertised < window {
            return Self::Advertised(advertised);
        }
        NonZeroU32::new(FULL_WINDOW_OUTPUT_TOKENS.min(window.get() / FULL_WINDOW_OUTPUT_DIVISOR))
            .map_or(Self::Unset, Self::FullWindowBounded)
    }

    /// The cap a request sends, when it sends one.
    #[must_use]
    pub const fn requested(self) -> Option<NonZeroU32> {
        match self {
            Self::Unset => None,
            Self::Advertised(tokens) | Self::FullWindowBounded(tokens) => Some(tokens),
        }
    }

    /// The tokens kept out of the input budget for the reply.
    #[must_use]
    pub const fn reserved(self) -> usize {
        match self.requested() {
            Some(tokens) => tokens.get() as usize,
            None => 0,
        }
    }
}

/// A bounded output cap for the turn's single retry of an empty limited reply.
#[must_use]
pub fn empty_length_retry_output_tokens(capabilities: &Capabilities) -> Option<NonZeroU32> {
    let bounded = capabilities
        .context_window()
        .map_or(FULL_WINDOW_OUTPUT_TOKENS, |window| {
            FULL_WINDOW_OUTPUT_TOKENS.min(window.get() / FULL_WINDOW_OUTPUT_DIVISOR)
        });
    NonZeroU32::new(bounded)
}

/// The effort override belongs to one resend, never the following tool step.
#[derive(Debug, Clone, Default)]
pub enum LengthResend {
    /// The next request uses the configured effort.
    #[default]
    Idle,
    /// A modified request is scheduled for the next step.
    Pending(ReasoningEffort),
    /// This step is the resend and cannot itself schedule another.
    Active(ReasoningEffort),
}

impl LengthResend {
    /// Advances the override along with the step budget.
    pub fn begin_step(&mut self) {
        *self = match std::mem::take(self) {
            Self::Pending(effort) => Self::Active(effort),
            Self::Idle | Self::Active(_) => Self::Idle,
        };
    }

    /// The configured effort unless this is the one modified request.
    #[must_use]
    pub fn effort<'a>(&'a self, configured: &'a ReasoningEffort) -> &'a ReasoningEffort {
        match self {
            Self::Active(effort) => effort,
            Self::Idle | Self::Pending(_) => configured,
        }
    }

    /// Whether another resend would repeat this reply's recovery attempt.
    #[must_use]
    pub fn is_active(&self) -> bool {
        matches!(self, Self::Active(_))
    }
}

/// Uses `low` only when the catalog lists it below the effort actually requested.
#[must_use]
#[expect(clippy::expect_used, reason = "\"low\" is a well-formed effort name")]
pub fn length_resend_effort(capabilities: &Capabilities, current: &ReasoningEffort) -> Option<ReasoningEffort> {
    let low = "low".parse::<ReasoningEffort>().expect("fixed effort name");
    let reasoning = capabilities.reasoning();
    let low_index = reasoning.selected_index(&low);
    let current_index = reasoning.selected_index(current);
    (low_index != 0 && (current_index == 0 || low_index < current_index)).then_some(low)
}

/// The output cap a request sends, when it sends one.
#[must_use]
pub fn request_max_output_tokens(capabilities: &Capabilities) -> Option<NonZeroU32> {
    OutputBudget::of(capabilities).requested()
}

#[cfg(test)]
mod tests;
