//! The session's own MCP runtime, as the carrier of prompt-hook calls.

use futures_util::future::LocalBoxFuture;
use trogonai_harness_mcp::call_result::CallStatus;
use trogonai_harness_tooling::OutputLimit;

use crate::prompt::context::AcpContext;
use crate::prompt::mcp_bridge::mcp_call_host_tool;
use crate::prompt_hook_runner::{HookCallError, HookToolCaller};
use crate::prompt_hooks::{HookToolResult, MAX_CONTEXT_BYTES};

impl<Transport> HookToolCaller for AcpContext<Transport> {
    fn call_hook_tool<'call>(
        &'call self,
        server: &'call str,
        tool: &'call str,
        arguments: String,
    ) -> LocalBoxFuture<'call, Result<HookToolResult, HookCallError>> {
        Box::pin(async move {
            // The envelope around the result costs bytes of its own; leave
            // room so context up to the injection cap arrives whole.
            let limit = OutputLimit {
                max_bytes: MAX_CONTEXT_BYTES * 2,
            };
            match mcp_call_host_tool(self, server, tool, &arguments, limit).await {
                Ok(Some(result)) => match result.status {
                    CallStatus::Success => HookToolResult::from_envelope(&result.model_output)
                        .ok_or_else(|| HookCallError::Failed("unreadable result".to_owned())),
                    CallStatus::ToolFailure => Err(HookCallError::ToolError),
                    other => Err(HookCallError::Failed(format!("{other:?}"))),
                },
                Ok(None) => Err(HookCallError::NoSuchTool {
                    server: server.to_owned(),
                    tool: tool.to_owned(),
                }),
                Err(error) => Err(HookCallError::Failed(format!("{error:?}"))),
            }
        })
    }
}
