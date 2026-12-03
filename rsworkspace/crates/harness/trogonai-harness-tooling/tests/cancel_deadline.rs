//! A cancelled call that never stops is abandoned at the cancel deadline.

use std::future::{Future, pending};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Waker};
use std::time::Duration;

use async_trait::async_trait;
use serde_json::{Value, json};
use trogonai_harness_contracts::{
    AllowAll, PermissionMode, PermissionTarget, Tool, ToolContext, ToolError, ToolOutcome, ToolRisk, ToolSpec,
};
use trogonai_harness_host::memory::{MemoryFileSystem, memory_host};
use trogonai_harness_host::{CancelToken, Timer};
use trogonai_harness_tooling::{Dispatcher, Registry};
use trogonai_harness_types::{SessionId, ToolCall, ToolCallId, ToolName, ToolStatus};

/// A tool that never returns, even once it is cancelled.
struct Deaf {
    spec: ToolSpec,
    dropped: Arc<AtomicBool>,
}

struct DropFlag(Arc<AtomicBool>);

impl Drop for DropFlag {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

#[async_trait(?Send)]
impl Tool for Deaf {
    fn spec(&self) -> &ToolSpec {
        &self.spec
    }

    async fn call(&self, _arguments: Value, _context: &ToolContext) -> Result<ToolOutcome, ToolError> {
        let _held = DropFlag(Arc::clone(&self.dropped));
        pending().await
    }
}

/// A timer that fires only when the test says so, recording what it was asked to wait.
#[derive(Default)]
struct Gate {
    open: AtomicBool,
    asked: Mutex<Vec<Duration>>,
}

#[async_trait]
impl Timer for Gate {
    async fn sleep(&self, duration: Duration) {
        self.asked.lock().expect("asked").push(duration);
        std::future::poll_fn(|_| {
            if self.open.load(Ordering::SeqCst) {
                Poll::Ready(())
            } else {
                Poll::Pending
            }
        })
        .await;
    }
}

fn deaf_dispatch(dropped: &Arc<AtomicBool>) -> (Dispatcher, ToolContext, ToolCall) {
    let name = ToolName::new("deaf").expect("tool name");
    let registry = Registry::new()
        .with(Arc::new(Deaf {
            spec: ToolSpec {
                name: name.clone(),
                description: String::new(),
                input_schema: json!({}),
                permission_target: PermissionTarget::ToolName,
                risk: ToolRisk::ReadOnly,
            },
            dropped: Arc::clone(dropped),
        }))
        .expect("registered tool");
    let context = ToolContext {
        host: memory_host(MemoryFileSystem::new()),
        session_id: SessionId::new("deadline-session").expect("session"),
        call_id: ToolCallId::new("deadline-call").expect("call"),
        mode: PermissionMode::Ask,
        workspace_roots: Vec::new(),
        home: None,
        tool_result_store: None,
        cancel: CancelToken::new(),
        trace_parent: None,
    };
    let call = ToolCall::local(context.call_id.clone(), name, "{}".to_owned());
    (Dispatcher::new(registry, Arc::new(AllowAll)), context, call)
}

#[test]
fn a_call_that_ignores_cancellation_is_abandoned_at_the_deadline() {
    let dropped = Arc::new(AtomicBool::new(false));
    let (dispatcher, context, call) = deaf_dispatch(&dropped);
    let gate = Arc::new(Gate::default());
    let deadline = Duration::from_secs(7);
    let dispatcher = dispatcher.with_cancel_deadline(gate.clone(), deadline);
    let mut dispatch = Box::pin(dispatcher.dispatch(&call, &context));
    let mut task = Context::from_waker(Waker::noop());
    assert!(dispatch.as_mut().poll(&mut task).is_pending());
    assert!(
        gate.asked.lock().expect("asked").is_empty(),
        "nothing waits on a deadline before the call is cancelled"
    );

    context.cancel.cancel();
    assert!(
        dispatch.as_mut().poll(&mut task).is_pending(),
        "the tool is still given the deadline to answer"
    );
    assert_eq!(*gate.asked.lock().expect("asked"), vec![deadline]);
    assert!(!dropped.load(Ordering::SeqCst));

    gate.open.store(true, Ordering::SeqCst);
    let Poll::Ready(result) = dispatch.as_mut().poll(&mut task) else {
        panic!("the turn must be released once the deadline passes");
    };
    assert_eq!(result.status, ToolStatus::Cancelled);
    assert!(
        result.content.contains("may already have taken effect"),
        "{}",
        result.content
    );
    assert!(
        dropped.load(Ordering::SeqCst),
        "the abandoned call is dropped, which is what ends what it holds"
    );
}
