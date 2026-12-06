use super::FeaturedFamily;

/// What a trace line from this module is filed under.
pub(super) const TRACE_SCOPE: &str = "catalog";

/// How many models one provider contributes to the picker's highlights.
pub(super) const PICKER_PROVIDER_LIMIT: usize = 2;

/// The same, for the two providers a person picks from most.
pub(super) const EXTENDED_PICKER_PROVIDER_LIMIT: usize = 3;

/// The families the picker leads with, in the order they are shown.
///
/// These are product preferences, but the version filling each slot always
/// comes from the live catalog rather than a pinned identifier.
pub(super) const FEATURED_FAMILIES: [FeaturedFamily; 7] = [
    FeaturedFamily {
        family: "anthropic/claude-fable",
        count: 1,
    },
    FeaturedFamily {
        family: "openai/gpt",
        count: 1,
    },
    FeaturedFamily {
        family: "xai/grok-build",
        count: 1,
    },
    FeaturedFamily {
        family: "anthropic/claude-opus",
        count: 1,
    },
    FeaturedFamily {
        family: "zai/glm",
        count: 1,
    },
    FeaturedFamily {
        family: "deepseek/deepseek",
        count: 1,
    },
    FeaturedFamily {
        family: "minimax/minimax",
        count: 1,
    },
];
