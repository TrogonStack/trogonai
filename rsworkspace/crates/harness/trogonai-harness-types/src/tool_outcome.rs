//! How a tool call ended.

use serde::{Deserialize, Serialize};

/// How a tool call ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolOutcomeKind {
    /// It ran and finished.
    Completed,
    /// A permission decision stopped it.
    Denied,
    /// Somebody stopped it.
    Cancelled,
    /// It ran and failed.
    Failed,
    /// It was never run, and the model was told so.
    Deferred,
}

/// How a tool call ended, and the one line saying so.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolOutcome {
    /// How it ended.
    pub kind: ToolOutcomeKind,
    /// What to say about it.
    pub summary: String,
}

impl ToolOutcome {
    /// Records an ending and its summary.
    #[must_use]
    pub fn new(kind: ToolOutcomeKind, summary: impl Into<String>) -> Self {
        Self {
            kind,
            summary: summary.into(),
        }
    }
}
