#![allow(clippy::expect_used, clippy::panic)]

//! File effects respect cancellation at the real dispatch approval boundary.

#[path = "support/workspace_write.rs"]
mod workspace_write;

use std::future::{Future, pending};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::task::{Context, Poll, Wake, Waker};

use async_trait::async_trait;
use futures_executor::block_on;
use serde_json::{Value, json};
use trogonai_harness_contracts::{
    PermissionDecision, PermissionGate, PermissionMode, ToolAdvertisement, ToolContext, ToolSpec,
};
use trogonai_harness_host::memory::{MemoryFileSystem, memory_host};
use trogonai_harness_tooling::{Admission, Dispatcher};
use trogonai_harness_types::{SessionId, ToolCall, ToolCallId, ToolName, ToolStatus};

#[derive(Clone, Copy)]
enum Answer {
    Allow,
    Deny,
    CancelAdmission,
    CancelExecution,
    Wait,
}

struct Gate {
    answer: Answer,
    admissions: AtomicUsize,
    executions: AtomicUsize,
    dropped: Arc<AtomicBool>,
}

impl ToolAdvertisement for Gate {}

struct Waiting(Arc<AtomicBool>);
impl Drop for Waiting {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

#[async_trait]
impl PermissionGate for Gate {
    async fn evaluate(
        &self,
        _spec: &ToolSpec,
        _approval: bool,
        _arguments: &Value,
        context: &ToolContext,
    ) -> PermissionDecision {
        self.admissions.fetch_add(1, Ordering::SeqCst);
        match self.answer {
            Answer::Deny => PermissionDecision::policy_denied("fixture rejection"),
            Answer::CancelAdmission => {
                context.cancel.cancel();
                PermissionDecision::allow("late approval")
            }
            Answer::Wait => {
                let _waiting = Waiting(Arc::clone(&self.dropped));
                pending().await
            }
            _ => PermissionDecision::allow("fixture approval"),
        }
    }

    async fn evaluate_execution(
        &self,
        _spec: &ToolSpec,
        _approval: bool,
        _arguments: &Value,
        context: &ToolContext,
    ) -> PermissionDecision {
        self.executions.fetch_add(1, Ordering::SeqCst);
        if matches!(self.answer, Answer::CancelExecution) {
            context.cancel.cancel();
        }
        PermissionDecision::allow("fixture execution approval")
    }
}

struct Fixture {
    files: MemoryFileSystem,
    context: ToolContext,
    gate: Arc<Gate>,
    dispatcher: Dispatcher,
}

impl Fixture {
    fn new(answer: Answer) -> Self {
        let files = MemoryFileSystem::new()
            .with_directory("/workspace")
            .with_file("/workspace/note.txt", "before\n");
        let context = ToolContext {
            host: memory_host(files.clone()),
            cancel: trogonai_harness_host::CancelToken::new(),
            trace_parent: None,
            session_id: SessionId::new("file-session").expect("session"),
            call_id: ToolCallId::new("file-call").expect("call"),
            mode: PermissionMode::Ask,
            workspace_roots: vec![PathBuf::from("/workspace")],
            home: None,
            tool_result_store: None,
        };
        let gate = Arc::new(Gate {
            answer,
            admissions: AtomicUsize::new(0),
            executions: AtomicUsize::new(0),
            dropped: Arc::new(AtomicBool::new(false)),
        });
        let dispatcher = Dispatcher::new(workspace_write::registry(), gate.clone());
        Self {
            files,
            context,
            gate,
            dispatcher,
        }
    }

    fn call(&self, name: &str, arguments: Value) -> ToolCall {
        ToolCall::local(
            self.context.call_id.clone(),
            ToolName::new(name).expect("registered tool"),
            arguments.to_string(),
        )
    }

    fn write(&self) -> ToolCall {
        self.call("write_file", json!({"path":"note.txt", "content":"after\n"}))
    }

    fn assert_unchanged(&self) {
        assert_eq!(self.files.snapshot("/workspace/note.txt").as_deref(), Some("before\n"));
    }
}

#[derive(Default)]
struct Wakes(AtomicUsize);
impl Wake for Wakes {
    fn wake(self: Arc<Self>) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
    fn wake_by_ref(self: &Arc<Self>) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}

#[test]
fn an_already_cancelled_file_call_never_requests_approval_or_changes_the_file() {
    let fixture = Fixture::new(Answer::Allow);
    fixture.context.cancel.cancel();

    let result = block_on(fixture.dispatcher.dispatch(&fixture.write(), &fixture.context));

    assert_eq!(result.status, ToolStatus::Cancelled);
    assert_eq!(fixture.gate.admissions.load(Ordering::SeqCst), 0);
    fixture.assert_unchanged();
}

#[test]
fn cancellation_during_admission_cannot_be_overridden_by_a_late_approval() {
    let fixture = Fixture::new(Answer::CancelAdmission);

    let admitted = block_on(fixture.dispatcher.admit(&fixture.write(), &fixture.context));

    assert!(matches!(admitted, Admission::Refused(outcome) if outcome.status == ToolStatus::Cancelled));
    assert_eq!(fixture.gate.executions.load(Ordering::SeqCst), 0);
    fixture.assert_unchanged();
}

#[test]
fn cancellation_during_final_execution_approval_prevents_the_write() {
    let fixture = Fixture::new(Answer::CancelExecution);

    let result = block_on(fixture.dispatcher.dispatch(&fixture.write(), &fixture.context));

    assert_eq!(result.status, ToolStatus::Cancelled);
    assert_eq!(fixture.gate.admissions.load(Ordering::SeqCst), 1);
    assert_eq!(fixture.gate.executions.load(Ordering::SeqCst), 1);
    fixture.assert_unchanged();
}

#[test]
fn cancellation_after_admission_invalidates_the_unspent_file_authority() {
    let fixture = Fixture::new(Answer::Allow);
    let call = fixture.write();
    let Admission::Admitted(admitted) = block_on(fixture.dispatcher.admit(&call, &fixture.context)) else {
        panic!("the uncancelled call is permitted");
    };
    fixture.context.cancel.cancel();

    let result = block_on(fixture.dispatcher.run(admitted, &call.name, &fixture.context));

    assert_eq!(result.status, ToolStatus::Cancelled);
    fixture.assert_unchanged();
}

#[test]
fn cancellation_wakes_and_releases_a_pending_approval_without_a_file_effect() {
    let fixture = Fixture::new(Answer::Wait);
    let call = fixture.write();
    let mut dispatch = Box::pin(fixture.dispatcher.dispatch(&call, &fixture.context));
    let wakes = Arc::new(Wakes::default());
    let waker = Waker::from(wakes.clone());
    let mut context = Context::from_waker(&waker);
    assert!(dispatch.as_mut().poll(&mut context).is_pending());
    assert_eq!(fixture.gate.admissions.load(Ordering::SeqCst), 1);

    fixture.context.cancel.cancel();

    assert!(
        wakes.0.load(Ordering::SeqCst) > 0,
        "pending approval must register cancellation wakeup"
    );
    let Poll::Ready(result) = dispatch.as_mut().poll(&mut context) else {
        panic!("a cancelled approval must finish without an external approval response");
    };
    assert_eq!(result.status, ToolStatus::Cancelled);
    assert!(fixture.gate.dropped.load(Ordering::SeqCst));
    fixture.assert_unchanged();
}

#[test]
fn rejection_preserves_the_file_and_does_not_ask_for_execution_approval() {
    let fixture = Fixture::new(Answer::Deny);

    let result = block_on(fixture.dispatcher.dispatch(&fixture.write(), &fixture.context));

    assert_eq!(result.status, ToolStatus::Denied);
    assert_eq!(fixture.gate.admissions.load(Ordering::SeqCst), 1);
    assert_eq!(fixture.gate.executions.load(Ordering::SeqCst), 0);
    fixture.assert_unchanged();
}
