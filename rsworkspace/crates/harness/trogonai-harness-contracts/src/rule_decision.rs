//! What the stored rules say about a call.

use serde::{Deserialize, Serialize};

/// What the stored rules say about a call.
///
/// Lives here rather than beside the rule parser because the file-mutation
/// contract records one per permission target, and a tool crate must be able to
/// read that record without depending on the crate that decides it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RuleDecision {
    /// No rule matched. The caller falls back to its mode and classifiers.
    #[default]
    None,
    /// Permit without asking.
    Allow,
    /// Ask the user.
    Ask,
    /// Refuse.
    Deny,
}
