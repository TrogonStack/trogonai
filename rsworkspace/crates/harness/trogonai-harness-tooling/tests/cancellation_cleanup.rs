#![allow(clippy::expect_used, clippy::panic)]

//! Cancellation leaves started tools enough polls to settle their owned work.

use std::future::{Future, poll_fn};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::task::{Context, Poll, Waker};

use async_trait::async_trait;
use serde_json::{Value, json};
use trogonai_harness_contracts::{
    AllowAll, PermissionMode, PermissionTarget, Tool, ToolContext, ToolError, ToolOutcome, ToolRisk, ToolSpec,
};
use trogonai_harness_host::CancelToken;
use trogonai_harness_host::memory::{MemoryFileSystem, memory_host};
use trogonai_harness_tooling::{Dispatcher, Registry};
use trogonai_harness_types::{SessionId, ToolCall, ToolCallId, ToolName, ToolStatus};

struct OwnedWork {
    spec: ToolSpec,
    cleanup_polls: Arc<AtomicUsize>,
    stopped: Arc<AtomicBool>,
}

#[async_trait(?Send)]
impl Tool for OwnedWork {
    fn spec(&self) -> &ToolSpec {
        &self.spec
    }

    async fn call(&self, _arguments: Value, context: &ToolContext) -> Result<ToolOutcome, ToolError> {
        poll_fn(|task| {
            if !context.cancel.is_cancelled() {
                return Poll::Pending;
            }
            if self.cleanup_polls.fetch_add(1, Ordering::SeqCst) == 0 {
                task.waker().wake_by_ref();
                return Poll::Pending;
            }
            self.stopped.store(true, Ordering::SeqCst);
            Poll::Ready(Err(ToolError::Failed(
                json!({"ok":false, "error_code":"cleanup_cancelled"}).to_string(),
            )))
        })
        .await
    }
}

#[test]
fn cancellation_can_settle_owned_work_over_multiple_cleanup_polls() {
    let cleanup_polls = Arc::new(AtomicUsize::new(0));
    let stopped = Arc::new(AtomicBool::new(false));
    let name = ToolName::new("owned_work").expect("tool name");
    let registry = Registry::new()
        .with(Arc::new(OwnedWork {
            spec: ToolSpec {
                name: name.clone(),
                description: String::new(),
                input_schema: json!({}),
                permission_target: PermissionTarget::ToolName,
                risk: ToolRisk::ReadOnly,
                permission_category: None,
            },
            cleanup_polls: Arc::clone(&cleanup_polls),
            stopped: Arc::clone(&stopped),
        }))
        .expect("registered tool");
    let dispatcher = Dispatcher::new(registry, Arc::new(AllowAll));
    let context = ToolContext {
        host: memory_host(MemoryFileSystem::new()),
        session_id: SessionId::new("cleanup-session").expect("session"),
        call_id: ToolCallId::new("cleanup-call").expect("call"),
        mode: PermissionMode::Ask,
        workspace_roots: Vec::new(),
        home: None,
        tool_result_store: None,
        cancel: CancelToken::new(),
        trace_parent: None,
    };
    let call = ToolCall::local(context.call_id.clone(), name, "{}".to_owned());
    let mut dispatch = Box::pin(dispatcher.dispatch(&call, &context));
    let mut task = Context::from_waker(Waker::noop());
    assert!(dispatch.as_mut().poll(&mut task).is_pending());

    context.cancel.cancel();
    assert!(dispatch.as_mut().poll(&mut task).is_pending());
    assert_eq!(cleanup_polls.load(Ordering::SeqCst), 1);
    assert!(!stopped.load(Ordering::SeqCst));
    let Poll::Ready(result) = dispatch.as_mut().poll(&mut task) else {
        panic!("owned work must finish after cleanup");
    };

    assert!(stopped.load(Ordering::SeqCst));
    assert_eq!(cleanup_polls.load(Ordering::SeqCst), 2);
    assert_eq!(result.status, ToolStatus::Error);
    let structured: Value = serde_json::from_str(&result.content).expect("structured tool result");
    assert_eq!(structured["error_code"], "cleanup_cancelled");
}
