use trogonai_harness_contracts::failure::permission_denial_reason;
use trogonai_harness_types::ToolStatus;

pub(crate) fn is_denied(status: ToolStatus, content: &str) -> bool {
    // Durable failures no longer retain the live denial status.
    status == ToolStatus::Denied || (status == ToolStatus::Error && permission_denial_reason(content).is_some())
}
