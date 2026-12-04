//! The one host tool the host serves itself: running a command in the
//! workspace through the restricted executor it was given.
//!
//! The file tools are not here. Reading, writing and editing workspace files
//! are tool components the host loads and serves as roles, so the host makes no
//! workspace read or write of its own on a guest's behalf.

use crate::core::trogonstack::trogonai::host_tools::{Definition, RichContent, ToolResult};
use crate::core::trogonstack::trogonai_tool::types::{
    ActivityKind, ApprovalPolicy, LabelArgKind, PermissionTarget, Presentation, Risk,
};

mod constants;
pub(crate) use constants::WORKSPACE_EXECUTE;

/// Command tool advertised only when the host installed a workspace executor.
#[must_use]
pub fn workspace_tool() -> Definition {
    Definition {
        name: WORKSPACE_EXECUTE.to_owned(),
        description: trogonai_harness_tool_text::WORKSPACE_EXECUTE_DESCRIPTION.to_owned(),
        input_schema_json: trogonai_harness_tool_text::WORKSPACE_EXECUTE_SCHEMA.to_owned(),
        risk: Risk::Irreversible,
        approval_policy: ApprovalPolicy::Standard,
        permission_target: PermissionTarget::CommandCwd,
        requires_approval: true,
        available: true,
        provider_executed: false,
        runs_in_parallel: false,
        execution_policy: None,
        advertised: false,
        guidance: None,
        presentation: Presentation {
            activity: ActivityKind::Command,
            action_label: "Executing".to_owned(),
            completed_action_label: "Executed".to_owned(),
            label_arg_kind: LabelArgKind::Command,
            label_arg_default: "workspace command".to_owned(),
        },
        file_mutation: None,
    }
}

pub(crate) fn text_result(call_id: String, text: String, is_error: bool) -> ToolResult {
    ToolResult {
        call_id,
        is_error,
        content: vec![RichContent::Text(text)],
        spill: None,
        touched_paths: Vec::new(),
        coverage: None,
        read: None,
        usage: None,
        metadata: Vec::new(),
    }
}
