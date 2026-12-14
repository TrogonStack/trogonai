//! Verified GitHub pull request observations and maintainer-confirmed issue
//! automation. The domain decides typed intents; the runtime performs guarded
//! writes through the existing issue interface.

mod decider;
mod model;
mod state;

pub use decider::GitHubAutomationCommand;
pub use model::*;
pub use state::{
    GITHUB_AUTOMATION_EVENT_TYPE, GitHubAutomationEvent, GitHubAutomationState, MAX_AUDIT_ENTRIES,
    MAX_NOTIFICATIONS,
};

#[cfg(test)]
mod tests;
