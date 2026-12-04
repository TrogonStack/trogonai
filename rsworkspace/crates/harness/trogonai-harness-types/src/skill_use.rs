//! Which Agent Skill a tool call used, as telemetry reports it.

use serde::{Deserialize, Serialize};

/// The Agent Skill a call loaded, or the resource of one it read.
///
/// Only names: where the skill was read from is a path on someone's machine
/// and stays there.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillUse {
    /// The skill's catalog name.
    pub name: String,
    /// The skill-relative path of the resource read, such as
    /// `references/review_policy.md`, for a call that read one rather than
    /// loading the skill itself.
    #[serde(default)]
    pub resource: Option<String>,
}

impl SkillUse {
    /// A load of the skill named `name` itself.
    #[must_use]
    pub fn loaded(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            resource: None,
        }
    }

    /// A read of `resource`, relative to the skill named `name`.
    #[must_use]
    pub fn reading(name: impl Into<String>, resource: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            resource: Some(resource.into()),
        }
    }
}
