//! How many tokens one turn, or one whole session, may spend before it has to stop.

use std::num::NonZeroU64;

/// Defines a token cap: a type of its own, so a turn budget and a session
/// ceiling cannot be handed to each other's checks, written and read the same way.
macro_rules! token_cap {
    ($(#[$doc:meta])* $name:ident, $what:literal) => {
        $(#[$doc])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash)]
        pub enum $name {
            #[doc = concat!("The ", $what, " spends what it needs.")]
            #[default]
            Unbounded,
            #[doc = concat!("The ", $what, " stops once its replies have used this many tokens.")]
            UpTo(NonZeroU64),
        }

        impl $name {
            /// The cap a count means, where zero means no cap at all.
            #[must_use]
            pub const fn from_count(count: u64) -> Self {
                match NonZeroU64::new(count) {
                    Some(limit) => Self::UpTo(limit),
                    None => Self::Unbounded,
                }
            }

            /// The count this cap is written as, which is zero when there is no cap.
            #[must_use]
            pub const fn count(self) -> u64 {
                match self {
                    Self::Unbounded => 0,
                    Self::UpTo(limit) => limit.get(),
                }
            }

            /// The cap a person typed, ignoring surrounding blanks.
            ///
            /// Blanks alone and text that is not a count mean the person did not say.
            #[must_use]
            pub fn parse(raw: &str) -> Option<Self> {
                let trimmed = raw.trim_matches([' ', '\t', '\r', '\n']);
                if trimmed.is_empty() {
                    return None;
                }
                trimmed.parse::<u64>().ok().map(Self::from_count)
            }

            #[doc = concat!("Whether a ", $what, " that has used `spent` tokens may start another step.")]
            #[must_use]
            pub const fn allows_more(self, spent: u64) -> bool {
                match self {
                    Self::Unbounded => true,
                    Self::UpTo(limit) => spent < limit.get(),
                }
            }

            /// The cap in force: the process override, then the configured cap, then
            /// the compiled default. An override that does not parse is not one.
            #[must_use]
            pub fn resolve(configured: Option<Self>, compiled_default: Self, process_override: Option<&str>) -> Self {
                process_override
                    .and_then(Self::parse)
                    .or(configured)
                    .unwrap_or(compiled_default)
            }
        }
    };
}

token_cap!(
    /// A cap on the tokens the model replies of one turn may use.
    ///
    /// Each reply the turn accepted counts its input and output tokens. A child
    /// turn gets its parent's cap as it is and counts only its own replies, so the
    /// cap bounds each turn, not a whole tree of delegated work.
    MaxTurnTokens,
    "turn"
);

token_cap!(
    /// A ceiling on the tokens one session may spend across all its turns.
    ///
    /// Each reply any of its turns accepted counts its input and output tokens,
    /// as do a tool's own model calls. A ceiling is a policy binding: its absence
    /// means no ceiling, never a cap of zero. A child session's replies count
    /// against its parent's ceiling and every ceiling above it.
    MaxSessionTokens,
    "session"
);

#[cfg(test)]
mod tests;
