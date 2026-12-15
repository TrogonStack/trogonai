#![allow(clippy::expect_used, clippy::unwrap_used)]

//! Worker takeover at synchronous tool admission boundaries.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use async_trait::async_trait;
use futures_executor::block_on;
use futures_util::FutureExt;
use trogonai_harness_contracts::{
    AllowAll, PermissionDecision, PermissionGate, PermissionMode, PermissionTarget, Tool, ToolAdvertisement,
    ToolContext, ToolError, ToolOutcome, ToolRisk, ToolSpec,
};
use trogonai_harness_host::handoff::{ClaimRequest, HandoffStore, RecoveryLimit, WorkerClaim, WorkerId};
use trogonai_harness_host::journal::JournalId;
use trogonai_harness_host::memory::{MemoryFileSystem, MemoryJournalStore, memory_host};
use trogonai_harness_tooling::{Dispatcher, Registry};
use trogonai_harness_types::{SessionId, ToolCall, ToolCallId, ToolName, ToolStatus, UnixMillis};

#[derive(Clone)]
struct Takeover {
    store: Arc<MemoryJournalStore>,
    claim: WorkerClaim,
}

impl Takeover {
    fn new() -> Self {
        let store = Arc::new(MemoryJournalStore::default());
        let claim = block_on(store.claim(ClaimRequest {
            journal_id: JournalId::new("session").unwrap(),
            worker: WorkerId::new("first").unwrap(),
            predecessor: None,
            deadline: UnixMillis::new(1_000),
            recovery_limit: RecoveryLimit::default(),
        }))
        .unwrap();
        Self { store, claim }
    }

    fn run(&self) {
        self.store
            .claim(ClaimRequest {
                journal_id: self.claim.journal_id().clone(),
                worker: WorkerId::new("successor").unwrap(),
                predecessor: Some(self.claim.epoch()),
                deadline: UnixMillis::new(1_000),
                recovery_limit: RecoveryLimit::default(),
            })
            .now_or_never()
            .expect("memory claim is immediately ready")
            .unwrap();
    }
}

struct Effect {
    spec: ToolSpec,
    validation: Option<Takeover>,
    during_call: Option<Takeover>,
    calls: Arc<AtomicUsize>,
}

#[async_trait(?Send)]
impl Tool for Effect {
    fn spec(&self) -> &ToolSpec {
        &self.spec
    }

    fn validate(&self, _arguments: &serde_json::Value) -> Result<(), String> {
        if let Some(takeover) = &self.validation {
            takeover.run();
        }
        Ok(())
    }

    async fn call(&self, _arguments: serde_json::Value, _context: &ToolContext) -> Result<ToolOutcome, ToolError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        if let Some(takeover) = &self.during_call {
            takeover.run();
        }
        Ok(ToolOutcome::text("external effect result"))
    }
}

struct TakeoverGate(Takeover);

impl ToolAdvertisement for TakeoverGate {}

#[async_trait]
impl PermissionGate for TakeoverGate {
    async fn evaluate(
        &self,
        _spec: &ToolSpec,
        _approval: bool,
        _arguments: &serde_json::Value,
        _context: &ToolContext,
    ) -> PermissionDecision {
        self.0.run();
        PermissionDecision::allow("approved")
    }
}

fn context() -> ToolContext {
    ToolContext {
        cancel: trogonai_harness_host::CancelToken::new(),
        trace_parent: None,
        host: memory_host(MemoryFileSystem::new()),
        session_id: SessionId::new("session").unwrap(),
        call_id: ToolCallId::new("call").unwrap(),
        mode: PermissionMode::Yolo,
        workspace_roots: vec![],
        home: None,
        tool_result_store: None,
    }
}

fn verify_takeover(validation: bool, replace_registry: bool) {
    let takeover = Takeover::new();
    let calls = Arc::new(AtomicUsize::new(0));
    let registry = Registry::new()
        .with(Arc::new(Effect {
            spec: ToolSpec {
                name: ToolName::new("probe").unwrap(),
                description: String::new(),
                input_schema: serde_json::json!({}),
                permission_target: PermissionTarget::ToolName,
                risk: ToolRisk::ReadOnly,
                permission_category: None,
            },
            validation: validation.then(|| takeover.clone()),
            during_call: None,
            calls: calls.clone(),
        }))
        .unwrap();
    let gate: Arc<dyn PermissionGate> = if validation {
        Arc::new(AllowAll)
    } else {
        Arc::new(TakeoverGate(takeover.clone()))
    };
    let dispatcher =
        Dispatcher::new(registry.clone(), gate).with_worker_claim(takeover.store.clone(), takeover.claim.clone());
    let dispatcher = if replace_registry {
        dispatcher.for_registry(registry)
    } else {
        dispatcher
    };
    let call = ToolCall::local(
        ToolCallId::new("call").unwrap(),
        ToolName::new("probe").unwrap(),
        "{}".into(),
    );
    takeover.store.check(&takeover.claim).unwrap();
    let outcome = block_on(dispatcher.dispatch(&call, &context()));
    assert_eq!(
        calls.load(Ordering::SeqCst),
        0,
        "the successor claimed during the admission callback"
    );
    assert_eq!(outcome.status, ToolStatus::Cancelled);
}

#[test]
fn validation_takeover_after_outer_authority_check_never_dispatches_effect() {
    verify_takeover(true, false);
}

#[test]
fn permission_gate_takeover_after_outer_authority_check_never_dispatches_effect() {
    verify_takeover(false, false);
}

#[test]
fn dynamic_registry_preserves_worker_fencing_during_admission() {
    verify_takeover(true, true);
}

#[test]
fn effect_dispatched_before_takeover_is_answered_cancelled_without_stale_result() {
    let takeover = Takeover::new();
    let calls = Arc::new(AtomicUsize::new(0));
    let registry = Registry::new()
        .with(Arc::new(Effect {
            spec: ToolSpec {
                name: ToolName::new("probe").unwrap(),
                description: String::new(),
                input_schema: serde_json::json!({}),
                permission_target: PermissionTarget::ToolName,
                risk: ToolRisk::ReadOnly,
                permission_category: None,
            },
            validation: None,
            during_call: Some(takeover.clone()),
            calls: calls.clone(),
        }))
        .unwrap();
    let dispatcher =
        Dispatcher::new(registry, Arc::new(AllowAll)).with_worker_claim(takeover.store.clone(), takeover.claim.clone());
    let call = ToolCall::local(
        ToolCallId::new("call").unwrap(),
        ToolName::new("probe").unwrap(),
        "{}".into(),
    );
    let outcome = block_on(dispatcher.dispatch(&call, &context()));
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(outcome.status, ToolStatus::Cancelled);
    assert!(!outcome.content.contains("external effect result"));
}
