use trogonai_harness_contracts::failure::permission_denial_reason;
use trogonai_harness_contracts::provider::ToolErrorPresentation;
use trogonai_harness_types::ToolStatus;

/// Keep legacy permission failures distinguishable even on text-only routes.
pub(crate) fn projected_text(status: ToolStatus, content: &str, presentation: ToolErrorPresentation) -> String {
    if status == ToolStatus::Error && (presentation == ToolErrorPresentation::Prefixed || is_denied(status, content)) {
        format!("Tool error: {content}")
    } else {
        content.to_owned()
    }
}

pub(crate) fn is_denied(status: ToolStatus, content: &str) -> bool {
    // Durable failures no longer retain the live denial status.
    status == ToolStatus::Denied || (status == ToolStatus::Error && permission_denial_reason(content).is_some())
}
