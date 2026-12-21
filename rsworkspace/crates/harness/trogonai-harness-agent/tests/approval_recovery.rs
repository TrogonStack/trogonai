//! A superseded permission question cannot leave an unanswered callback behind.

#![allow(clippy::expect_used, clippy::unwrap_used)]

use futures_executor::block_on;
use futures_util::FutureExt;
use std::cell::{Cell, RefCell};
use trogonai_harness_agent::prompt_queue::{PermissionSnapshot, PromptRoute, QueuedPrompt};
use trogonai_harness_agent::worker_runtime::{PermissionAskRefusedError, PermissionObserver, WorkerRuntime};
use trogonai_harness_agent::worker_state::PermissionSubmissionResult;
use trogonai_harness_contracts::permission::PermissionMode;
use trogonai_harness_host::trace::Tracer;
use trogonai_harness_permissions::{PermissionRequest, PromptAnswer, PromptResponse};
use trogonai_harness_types::{ModelId, ProviderAuthorization};

#[derive(Default)]
struct Observed {
    count: Cell<usize>,
    ids: RefCell<Vec<u64>>,
}

#[async_trait::async_trait(?Send)]
impl PermissionObserver for Observed {
    async fn observe(&self, request: &PermissionRequest) -> Result<(), PermissionAskRefusedError> {
        self.count.set(self.count.get() + 1);
        self.ids.borrow_mut().push(request.id());
        Ok(())
    }
}

fn running() -> (WorkerRuntime, Tracer) {
    let tracer = Tracer::disabled();
    let mut runtime = WorkerRuntime::new();
    runtime
        .enqueue_prompt(
            QueuedPrompt::new(
                "fixture turn",
                PromptRoute {
                    model: ModelId::new("rust/fixture1").unwrap(),
                    authorization: ProviderAuthorization::HostManaged,
                    credential_source: None,
                },
                PermissionSnapshot {
                    mode: PermissionMode::Ask,
                },
            ),
            &tracer,
        )
        .unwrap();
    runtime.try_take_next_prompt(&tracer).unwrap();
    (runtime, tracer)
}

#[test]
fn every_superseded_approval_callback_settles_and_each_current_question_has_one_owner() {
    let (mut runtime, tracer) = running();
    let observer = Observed::default();
    let mut asked = Vec::new();
    for _ in 0..171 {
        asked.push(
            block_on(runtime.ask_permission_observed(
                PermissionRequest::new(0, "the same fixture operation").unwrap(),
                Some(&observer),
                &tracer,
            ))
            .unwrap(),
        );
    }
    assert_eq!(observer.count.get(), 171);
    assert!(observer.ids.borrow().windows(2).all(|pair| pair[0] < pair[1]));
    let latest = asked.pop().unwrap();
    for superseded in asked {
        assert_eq!(
            superseded
                .answer()
                .now_or_never()
                .expect("every replaced callback is already settled")
                .answer(),
            PromptAnswer::Deny
        );
    }
    let first_id = runtime.snapshot_state().pending_permission.unwrap().request_id();
    assert_eq!(
        runtime.submit_permission_response(first_id, PromptResponse::new(PromptAnswer::Once, None), &tracer),
        PermissionSubmissionResult::Accepted
    );
    assert_eq!(latest.answer().now_or_never().unwrap().answer(), PromptAnswer::Once);
    assert_eq!(
        runtime.submit_permission_response(first_id, PromptResponse::new(PromptAnswer::Once, None), &tracer),
        PermissionSubmissionResult::NoPending
    );

    let next = block_on(runtime.ask_permission_observed(
        PermissionRequest::new(0, "the same fixture operation").unwrap(),
        Some(&observer),
        &tracer,
    ))
    .unwrap();
    let next_id = runtime.snapshot_state().pending_permission.unwrap().request_id();
    assert_ne!(first_id, next_id);
    assert_eq!(
        runtime.submit_permission_response(first_id, PromptResponse::new(PromptAnswer::Once, None), &tracer),
        PermissionSubmissionResult::Stale
    );
    assert_eq!(
        runtime.snapshot_state().pending_permission.unwrap().request_id(),
        next_id
    );
    assert_eq!(
        runtime.submit_permission_response(next_id, PromptResponse::new(PromptAnswer::Once, None), &tracer),
        PermissionSubmissionResult::Accepted
    );
    assert_eq!(next.answer().now_or_never().unwrap().answer(), PromptAnswer::Once);
    let abandoned =
        block_on(runtime.ask_permission(PermissionRequest::new(0, "owner is closing").unwrap(), &tracer)).unwrap();
    drop(runtime);
    assert_eq!(
        abandoned
            .answer()
            .now_or_never()
            .expect("owner shutdown settles its callback")
            .answer(),
        PromptAnswer::Deny
    );
}
