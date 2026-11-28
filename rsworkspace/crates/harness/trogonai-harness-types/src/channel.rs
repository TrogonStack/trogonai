//! Which stream of builds the runtime follows.

use serde::{Deserialize, Serialize};

/// A stream of builds.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Channel {
    /// Released builds.
    #[default]
    Stable,
    /// Builds cut from the trunk.
    Dev,
}

impl Channel {
    /// The channel a configured value names.
    ///
    /// Returns `None` rather than a default for anything else: silently following stable when a
    /// person asked for something the runtime did not recognize is how a machine ends up on a channel
    /// nobody chose.
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        if raw.eq_ignore_ascii_case("stable") {
            return Some(Self::Stable);
        }
        if raw.eq_ignore_ascii_case("dev") {
            return Some(Self::Dev);
        }
        None
    }

    /// The name this channel is written as.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Stable => "stable",
            Self::Dev => "dev",
        }
    }
}

impl std::fmt::Display for Channel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.label())
    }
}

#[cfg(test)]
mod tests;
