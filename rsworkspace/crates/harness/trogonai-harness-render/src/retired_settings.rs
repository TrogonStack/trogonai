//! Render still threads the old knobs through a few menus and transcript paths; these types keep those call sites typed while they collapse onto the post-removal defaults (prompt-rail cards, no tint bar, `collapse_tool_calls` for groups).

/// How much of itself the session used to show.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash)]
pub enum PresentationMode {
    /// Only what the person needs to see.
    #[default]
    Minimal,
    /// Everything an earlier release showed.
    Legacy,
}

impl PresentationMode {
    /// The token this mode was written as.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Minimal => "minimal",
            Self::Legacy => "legacy",
        }
    }
}

/// How the input area used to be set apart.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash)]
pub enum InputAppearance {
    /// Rules above and below the input.
    Lines,
    /// A tinted background behind the input.
    #[default]
    Tint,
}

impl InputAppearance {
    /// The token this appearance was written as.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Lines => "lines",
            Self::Tint => "tint",
        }
    }
}
