//! What a turn shows the model about the project it is working in.

use trogonai_harness_agent::context_contract::{GatheredContextSnapshot, InitialContextInput, Registry};

/// The project context one turn was given, and whether it is shown at all.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TurnProjectContext {
    /// What the one gather before the turn found.
    gathered: GatheredContextSnapshot,
    /// Whether this connection gathers project context at all.
    enabled: bool,
}

impl TurnProjectContext {
    /// A turn that shows the model what `gathered` found.
    #[must_use]
    pub const fn shown(gathered: GatheredContextSnapshot) -> Self {
        Self {
            gathered,
            enabled: true,
        }
    }

    /// A turn on a connection that gathers no project context.
    ///
    /// What was gathered is not carried, because a connection with gathering
    /// turned off never gathered: this is the absence of the whole feature,
    /// not a snapshot being withheld.
    #[must_use]
    pub fn withheld() -> Self {
        Self::default()
    }

    /// The project context the model actually sees, empty when it sees none.
    #[must_use]
    pub fn model_visible(&self) -> &str {
        if !self.enabled {
            return "";
        }
        self.gathered.model_visible_text()
    }

    /// The gather this was built from, for a caller that needs more of it
    /// than the model sees.
    #[must_use]
    pub const fn gathered(&self) -> &GatheredContextSnapshot {
        &self.gathered
    }
}

/// Gathers what a connection has to say about its project, fresh.
///
/// Clearing has no counterpart here: the caller holds whatever [`TurnProjectContext`] this
/// replaces and drops it when the new one takes its place, the same as any other owned value.
///
/// There is nothing this function can fail with, so it does not.
#[must_use]
pub async fn refresh_project_context(
    enabled: bool,
    registry: &Registry,
    input: &InitialContextInput<'_>,
) -> TurnProjectContext {
    if !enabled {
        return TurnProjectContext::withheld();
    }
    TurnProjectContext::shown(registry.gather_default_snapshot(input).await)
}

#[cfg(test)]
mod tests;
