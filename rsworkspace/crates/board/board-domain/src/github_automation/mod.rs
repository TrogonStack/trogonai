//! Verified GitHub pull request observations and maintainer-confirmed issue
//! automation. The domain decides typed intents; the runtime performs guarded
//! writes through the existing issue interface.

mod constants;
mod decider;
mod model;
mod state;

pub use constants::{
    GITHUB_AUTOMATION_EVENT_TYPE, GITHUB_AUTOMATION_RULE_ID, MAX_AUDIT_ENTRIES, MAX_NOTIFICATIONS,
    MAX_REQUIRED_APPROVALS,
};
pub use decider::GitHubAutomationCommand;
pub use model::*;
pub use state::{GitHubAutomationEvent, GitHubAutomationState};

#[cfg(test)]
mod tests;
