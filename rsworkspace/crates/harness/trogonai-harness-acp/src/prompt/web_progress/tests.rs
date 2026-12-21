use trogonai_harness_agent::tool_contracts::ToolExecutionStatus;
use trogonai_harness_permissions::grant::SessionGrants;
use trogonai_harness_tooling::command_admission::ToolExecutionAuthority;
use trogonai_harness_types::{ToolCall, ToolCallId as ToolCallIdType, ToolName};

use super::*;

fn a_request(session_grants: &SessionGrants) -> ToolExecutionRequest<'_> {
    let call = ToolCall::local(
        ToolCallIdType::new("q-call").expect("valid tool call id"),
        ToolName::new("web_search").expect("valid tool name"),
        "{}".to_owned(),
    );
    ToolExecutionRequest::new(call, ToolExecutionAuthority::Ordinary, session_grants, &[], 8192)
}

#[test]
fn a_host_that_cannot_run_tools_answers_every_call_as_unavailable() {
    let session_grants = SessionGrants::new();
    let result = execute_web_tool_call(a_request(&session_grants)).expect("never errors");
    assert_eq!(result.status, ToolExecutionStatus::Failure);
    assert_eq!(
        result.model_output,
        "Tools are unavailable in the current JavaScript host."
    );
}
