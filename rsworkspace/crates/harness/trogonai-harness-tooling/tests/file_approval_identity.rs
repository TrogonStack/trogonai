#![allow(clippy::expect_used, clippy::panic)]

//! Approved file actions retain their caller and execution context.

#[path = "support/workspace_write.rs"]
mod workspace_write;

use std::path::PathBuf;
use std::sync::Arc;

use futures_executor::block_on;
use serde_json::json;
use trogonai_harness_contracts::{AllowAll, PermissionMode, ToolContext};
use trogonai_harness_host::CancelToken;
use trogonai_harness_host::handoff::{ClaimRequest, HandoffStore, RecoveryLimit, WorkerId};
use trogonai_harness_host::journal::JournalId;
use trogonai_harness_host::memory::{MemoryFileSystem, MemoryJournalStore, memory_host};
use trogonai_harness_tooling::{Admission, Dispatcher};
use trogonai_harness_types::{SessionId, ToolCall, ToolCallId, ToolName, ToolStatus, UnixMillis};

struct Fixture {
    files: MemoryFileSystem,
    context: ToolContext,
    dispatcher: Dispatcher,
}

impl Fixture {
    fn new() -> Self {
        let files = MemoryFileSystem::new()
            .with_directory("/workspace")
            .with_directory("/other")
            .with_file("/workspace/note.txt", "approved workspace\n")
            .with_file("/other/note.txt", "other workspace\n");
        let context = ToolContext {
            host: memory_host(files.clone()),
            session_id: SessionId::new("approved-session").expect("session"),
            call_id: ToolCallId::new("approved-call").expect("call"),
            mode: PermissionMode::Ask,
            workspace_roots: vec![PathBuf::from("/workspace")],
            home: Some(PathBuf::from("/workspace")),
            tool_result_store: None,
            cancel: CancelToken::new(),
            trace_parent: None,
        };
        Self {
            files,
            context,
            dispatcher: Dispatcher::new(workspace_write::registry(), Arc::new(AllowAll)),
        }
    }

    fn reconstructed_context(&self) -> ToolContext {
        ToolContext {
            host: self.context.host.clone(),
            session_id: self.context.session_id.clone(),
            call_id: self.context.call_id.clone(),
            mode: self.context.mode,
            workspace_roots: self.context.workspace_roots.clone(),
            home: self.context.home.clone(),
            tool_result_store: None,
            cancel: self.context.cancel.clone(),
            trace_parent: None,
        }
    }

    fn write(&self) -> ToolCall {
        ToolCall::local(
            self.context.call_id.clone(),
            ToolName::new("write_file").expect("registered tool"),
            json!({"path":"note.txt", "content":"changed\n"}).to_string(),
        )
    }

    fn assert_rejected(&self, replacement: &ToolContext) {
        let call = self.write();
        let Admission::Admitted(admitted) = block_on(self.dispatcher.admit(&call, &self.context)) else {
            panic!("the original file action must be approved");
        };
        let result = block_on(self.dispatcher.run(admitted, &call.name, replacement));

        assert_eq!(result.status, ToolStatus::Error);
        assert!(result.content.contains("not admitted"), "{}", result.content);
        assert!(result.touched_paths.is_empty());
        assert_eq!(
            self.files.snapshot("/workspace/note.txt").as_deref(),
            Some("approved workspace\n")
        );
        assert_eq!(
            self.files.snapshot("/other/note.txt").as_deref(),
            Some("other workspace\n")
        );
    }
}

#[test]
fn an_approved_file_action_cannot_be_run_by_another_session() {
    let fixture = Fixture::new();
    let mut replacement = fixture.reconstructed_context();
    replacement.session_id = SessionId::new("other-session").expect("session");

    fixture.assert_rejected(&replacement);
}

#[test]
fn an_approved_relative_file_action_cannot_be_rebound_to_another_workspace() {
    let fixture = Fixture::new();
    let mut replacement = fixture.reconstructed_context();
    replacement.workspace_roots = vec![PathBuf::from("/other")];

    fixture.assert_rejected(&replacement);
}

#[test]
fn an_approved_file_action_cannot_be_run_against_another_host() {
    let fixture = Fixture::new();
    let other_files = MemoryFileSystem::new()
        .with_directory("/workspace")
        .with_file("/workspace/note.txt", "other host\n");
    let mut replacement = fixture.reconstructed_context();
    replacement.host = memory_host(other_files.clone());

    fixture.assert_rejected(&replacement);
    assert_eq!(
        other_files.snapshot("/workspace/note.txt").as_deref(),
        Some("other host\n")
    );
}

#[test]
fn an_approved_file_action_cannot_change_permission_mode() {
    let fixture = Fixture::new();
    let mut replacement = fixture.reconstructed_context();
    replacement.mode = PermissionMode::Yolo;

    fixture.assert_rejected(&replacement);
}

#[test]
fn an_approved_file_action_cannot_change_home_scope() {
    let fixture = Fixture::new();
    let mut replacement = fixture.reconstructed_context();
    replacement.home = Some(PathBuf::from("/other"));

    fixture.assert_rejected(&replacement);
}

#[test]
fn a_fresh_cancellation_scope_cannot_resurrect_an_approved_file_action() {
    let fixture = Fixture::new();
    let call = fixture.write();
    let Admission::Admitted(admitted) = block_on(fixture.dispatcher.admit(&call, &fixture.context)) else {
        panic!("the original file action must be approved");
    };
    let mut replacement = fixture.reconstructed_context();
    replacement.cancel = CancelToken::new();
    fixture.context.cancel.cancel();

    let result = block_on(fixture.dispatcher.run(admitted, &call.name, &replacement));

    assert_eq!(result.status, ToolStatus::Error);
    assert!(result.touched_paths.is_empty());
    assert_eq!(
        fixture.files.snapshot("/workspace/note.txt").as_deref(),
        Some("approved workspace\n")
    );
}

#[test]
fn another_dispatcher_cannot_spend_authority_from_a_revoked_worker() {
    let fixture = Fixture::new();
    let store = Arc::new(MemoryJournalStore::default());
    let claim = block_on(store.claim(ClaimRequest {
        journal_id: JournalId::new("approved-journal").expect("journal"),
        worker: WorkerId::new("approved-worker").expect("worker"),
        predecessor: None,
        deadline: UnixMillis::new(1_000),
        recovery_limit: RecoveryLimit::default(),
    }))
    .expect("initial worker claim");
    let original = Dispatcher::new(workspace_write::registry(), Arc::new(AllowAll))
        .with_worker_claim(store.clone(), claim.clone());
    let call = fixture.write();
    let Admission::Admitted(admitted) = block_on(original.admit(&call, &fixture.context)) else {
        panic!("the original worker must approve the file action");
    };
    block_on(store.claim(ClaimRequest {
        journal_id: claim.journal_id().clone(),
        worker: WorkerId::new("successor-worker").expect("worker"),
        predecessor: Some(claim.epoch()),
        deadline: UnixMillis::new(1_000),
        recovery_limit: RecoveryLimit::default(),
    }))
    .expect("successor worker claim");
    assert!(store.check(&claim).is_err());

    let result = block_on(fixture.dispatcher.run(admitted, &call.name, &fixture.context));

    assert_eq!(result.status, ToolStatus::Error);
    assert!(result.touched_paths.is_empty());
    assert_eq!(
        fixture.files.snapshot("/workspace/note.txt").as_deref(),
        Some("approved workspace\n")
    );
}

#[test]
fn the_original_approved_context_can_execute_the_file_action() {
    let fixture = Fixture::new();
    let call = fixture.write();
    let Admission::Admitted(admitted) = block_on(fixture.dispatcher.admit(&call, &fixture.context)) else {
        panic!("the original file action must be approved");
    };

    let result = block_on(fixture.dispatcher.run(admitted, &call.name, &fixture.context));

    assert_eq!(result.status, ToolStatus::Success);
    assert_eq!(result.touched_paths, [PathBuf::from("/workspace/note.txt")]);
    assert_eq!(
        fixture.files.snapshot("/workspace/note.txt").as_deref(),
        Some("changed\n")
    );
    assert_eq!(
        fixture.files.snapshot("/other/note.txt").as_deref(),
        Some("other workspace\n")
    );
}
