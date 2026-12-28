use std::num::NonZeroU64;

/// Maximum durable events for one input stream: request plus one terminal.
pub const INPUT_HISTORY_LIMIT: NonZeroU64 = NonZeroU64::MIN.saturating_add(1);

/// Upper bound on request lifetime from the host clock, in milliseconds.
pub const INPUT_MAX_LIFETIME_MS: u64 = 300_000;

/// Fixed non-sensitive question for the first safe user-facing choice.
pub const REVIEW_QUESTION: &str = "Which review should run next?";

pub(super) const REQUESTED: &str = "trogonai.teams.input.v1alpha1.InputRequested";
pub(super) const ANSWERED: &str = "trogonai.teams.input.v1alpha1.InputAnswered";
pub(super) const WITHDRAWN: &str = "trogonai.teams.input.v1alpha1.InputWithdrawn";
