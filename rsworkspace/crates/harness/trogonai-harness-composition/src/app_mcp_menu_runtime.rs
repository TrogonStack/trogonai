//! Application composition for MCP menu trust mutations and profile edits.

use trogonai_harness_config::StoreError;
use trogonai_harness_mcp::menu_state::{ConfirmationAnswer, Event, Screen, State};

/// MCP menu actions that change project trust.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum McpMenuAction {
    /// Approves the selected pending server.
    TrustApprove,
    /// Rejects the selected workspace server.
    TrustReject,
    /// Approves every pending server.
    TrustApproveAll,
    /// Clears saved project MCP choices.
    TrustReset,
}

/// A key that can answer an open MCP menu confirmation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum McpConfirmationKey {
    /// Left arrow.
    Left,
    /// Right arrow.
    Right,
    /// Enter.
    Enter,
}

/// What `key` does while the menu asks a question.
///
/// A question asked on the choice's own row is answered with the arrows: left
/// chooses yes and right chooses no, and Enter acts on the chosen answer.
/// Every other confirmation takes only Enter, so an arrow can never approve
/// or reset by accident.
#[must_use]
pub fn confirmation_event(state: &State, key: McpConfirmationKey) -> Option<Event> {
    if !state.active || state.screen != Screen::Confirm {
        return None;
    }
    let in_place = state
        .confirmation_action
        .is_some_and(trogonai_harness_mcp::menu_state::Action::asks_in_place);
    match key {
        McpConfirmationKey::Enter => Some(Event::AcceptConfirmation),
        McpConfirmationKey::Left if in_place => Some(Event::AnswerConfirmation(ConfirmationAnswer::Yes)),
        McpConfirmationKey::Right if in_place => Some(Event::AnswerConfirmation(ConfirmationAnswer::No)),
        McpConfirmationKey::Left | McpConfirmationKey::Right => None,
    }
}

/// Borrowed add-form fields owned by the MCP menu view.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct McpMenuAddForm<'a> {
    /// Server name entered on the form.
    pub name: &'a str,
    /// Command executable or HTTP URL entered on the form.
    pub target: &'a str,
    /// Space- or tab-separated command arguments.
    pub arguments: &'a str,
}

pub use trogonai_harness_config::{ProjectMcpAction, ProjectMcpMutationOutcome};

/// Result of attempting a project MCP settings mutation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProjectMcpMutationAttempt {
    /// The mutation finished with an outcome the menu can react to.
    Outcome(ProjectMcpMutationOutcome),
    /// The mutation failed before an outcome was known.
    Failure(StoreError),
}

/// Application effects used when trust mutation commits indeterminately.
pub trait McpMenuTrustFailureApplication {
    /// Failure returned by an application-owned effect.
    type Error;

    /// Writes menu feedback after a handled indeterminate commit.
    fn mcp_set_menu_feedback(&mut self, message: &str) -> Result<(), Self::Error>;
    /// Returns the MCP menu to the server list.
    fn mcp_return_menu_to_servers(&mut self);
    /// Retires live MCP authority after a trust reduction.
    fn begin_mcp_menu_authority_reduction(&mut self, rebuild: bool, generation: u64) -> Result<(), Self::Error>;
    /// Records a menu effect failure without aborting the caller.
    fn mcp_record_menu_effect_failure(&mut self, generation: u64, error: Self::Error) -> Result<(), Self::Error>;
}

/// Application surface for MCP menu trust mutations.
pub trait McpMenuRuntimeApplication: McpMenuTrustFailureApplication {
    /// Attempts a project-scoped MCP trust mutation.
    fn attempt_project_mcp_mutation(&mut self, action: ProjectMcpAction) -> ProjectMcpMutationAttempt;
}

/// Returns whether a trust action reduces live MCP authority.
#[must_use]
pub fn action_reduces_authority(action: McpMenuAction) -> bool {
    matches!(action, McpMenuAction::TrustReject | McpMenuAction::TrustReset)
}

#[cfg(test)]
#[path = "app_mcp_menu_runtime_tests.rs"]
mod tests;
