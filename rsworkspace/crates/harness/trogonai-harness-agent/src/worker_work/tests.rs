use trogonai_harness_contracts::permission::PermissionMode;
use trogonai_harness_subagent::managed_owner::SteeringReceipt;
use trogonai_harness_tooling::subagent_label::SteeringDelivery;
use trogonai_harness_types::gateway::Credential;
use trogonai_harness_types::{ModelId, ProviderId};

use super::*;
use crate::prompt_queue::{PermissionSnapshot, PromptRoute, QueuedPrompt};
use trogonai_harness_host::trace::{CapturingTraceSink, ScopeFilter, Tracer};

fn route() -> PromptRoute {
    PromptRoute {
        model: ModelId::new("anthropic/claude-opus-5").expect("model"),
        authorization: Credential::new("secret").expect("credential").into(),
        credential_source: None,
    }
}

fn permission() -> PermissionSnapshot {
    PermissionSnapshot {
        mode: PermissionMode::Auto,
    }
}

fn prompt(text: &str) -> QueuedPrompt {
    QueuedPrompt::new(text, route(), permission())
}

#[test]
fn compaction_status_tracks_queue_and_active_state() {
    let mut runtime = WorkerRuntime::new();
    assert_eq!(runtime.context_compaction_status(), ContextCompactionStatus::Idle);
    runtime.queued_context_compaction = Some(ContextCompactionTask {
        turn_id: TurnId::new(1),
        operation_id: None,
        model: route().model,
        provider: ProviderId::Gateway,
        authorization: route().authorization.clone(),
        credential_source: None,
        history: Vec::new(),
        unversioned_history_count: 0,
    });
    assert_eq!(runtime.context_compaction_status(), ContextCompactionStatus::Queued);
    runtime.active_context_compaction = true;
    assert_eq!(runtime.context_compaction_status(), ContextCompactionStatus::Running);
}

#[test]
fn plain_steering_is_consumed_at_a_model_boundary() {
    let tracer = Tracer::disabled();
    let mut runtime = WorkerRuntime::new();
    runtime.enqueue_prompt(prompt("running"), &tracer).expect("enqueue");
    runtime.try_take_next_prompt(&tracer).expect("take prompt");
    runtime.queued.push(QueuedPrompt {
        delivery: PromptDelivery::ActiveTurn(runtime.active_turn_id.expect("active")),
        ..prompt("also do this")
    });
    let result = runtime.take_steering_boundary(
        runtime.active_turn_id.expect("active"),
        SteeringBoundaryKind::Model,
        &tracer,
    );
    assert_eq!(
        result,
        SteeringBoundaryResult::ContinueTurn(vec!["also do this".to_owned()])
    );
    assert!(runtime.queued.is_empty());
}

#[test]
fn steering_boundary_records_kind_and_outcome() {
    let sink = std::sync::Arc::new(CapturingTraceSink::new());
    let tracer = Tracer::disabled()
        .with_scopes(ScopeFilter::configured(Some(WORKER_TRACE_SCOPE)))
        .with_sink(sink.clone());
    let mut runtime = WorkerRuntime::new();
    assert!(runtime.begin_direct_processing(TurnId::new(41)));
    runtime.queued.push(QueuedPrompt {
        delivery: PromptDelivery::ActiveTurn(TurnId::new(41)),
        ..prompt("review feedback")
    });

    assert!(matches!(
        runtime.take_steering_boundary(TurnId::new(41), SteeringBoundaryKind::Finalizing, &tracer,),
        SteeringBoundaryResult::ContinueTurn(_)
    ));

    let written = sink.written();
    assert!(written.contains("steering_boundary_check"));
    assert!(written.contains("turn_id=41"));
    assert!(written.contains("kind=finalizing outcome=continue_turn"));
}

#[test]
fn managed_steering_marks_its_receipt_applied_without_a_user_feedback_event() {
    let tracer = Tracer::disabled();
    let mut runtime = WorkerRuntime::new();
    assert!(runtime.begin_direct_processing(TurnId::new(41)));
    let receipt = SteeringReceipt::new();
    let managed = QueuedPrompt {
        steering_receipt: Some(receipt.clone()),
        ..prompt("review feedback")
    };
    assert!(runtime.admit_active_steering(managed, &tracer).expect("admission"));

    assert_eq!(
        runtime.take_steering_boundary(TurnId::new(41), SteeringBoundaryKind::Finalizing, &tracer,),
        SteeringBoundaryResult::ContinueTurn(vec!["review feedback".to_owned()])
    );
    assert_eq!(receipt.load(), SteeringDelivery::Applied);
    assert!(runtime.events.is_empty());
}

#[test]
fn managed_steering_left_queued_at_worker_teardown_is_not_applied() {
    let tracer = Tracer::disabled();
    let receipt = SteeringReceipt::new();
    {
        let mut runtime = WorkerRuntime::new();
        assert!(runtime.begin_direct_processing(TurnId::new(41)));
        let managed = QueuedPrompt {
            steering_receipt: Some(receipt.clone()),
            ..prompt("must not disappear")
        };
        assert!(runtime.admit_active_steering(managed, &tracer).expect("admission"));
        assert_eq!(receipt.load(), SteeringDelivery::Queued);
    }

    assert_eq!(receipt.load(), SteeringDelivery::NotApplied);
}

#[test]
fn work_is_taken_in_compaction_before_prompts() {
    let tracer = Tracer::disabled();
    let mut runtime = WorkerRuntime::new();
    runtime.queued_context_compaction = Some(ContextCompactionTask {
        turn_id: TurnId::new(3),
        operation_id: None,
        model: route().model,
        provider: ProviderId::Gateway,
        authorization: route().authorization.clone(),
        credential_source: None,
        history: Vec::new(),
        unversioned_history_count: 0,
    });
    runtime.enqueue_prompt(prompt("later"), &tracer).expect("enqueue");
    let work = runtime.try_take_next_work(&tracer).expect("compaction first");
    assert!(matches!(work, WorkItem::CompactContext(_)));
}

#[test]
fn active_steering_is_admitted_only_while_a_turn_is_processing() {
    let tracer = Tracer::disabled();
    let mut runtime = WorkerRuntime::new();
    assert!(
        !runtime
            .admit_active_steering(prompt("too early"), &tracer)
            .expect("admission")
    );
    runtime
        .begin_direct_processing(TurnId::new(7))
        .then_some(())
        .expect("processing");
    assert!(
        runtime
            .admit_active_steering(prompt("steer now"), &tracer)
            .expect("admission")
    );
    assert_eq!(runtime.queued.len(), 1);
    assert_eq!(runtime.queued[0].delivery.active_turn_id(), Some(TurnId::new(7)));
}

#[test]
fn steering_during_in_turn_compaction_waits_without_cancelling() {
    let tracer = Tracer::disabled();
    let mut runtime = WorkerRuntime::new();
    assert!(runtime.begin_direct_processing(TurnId::new(41)));
    let operation = runtime.begin_compaction_activity(
        Origin::Automatic,
        Some(TurnId::new(41)),
        trogonai_harness_types::UnixMillis::new(0),
    );
    runtime.run_compaction_activity(operation, Stage::Summary);

    runtime
        .admit_prompt_internal(prompt("steer"), true, &tracer)
        .expect("admission");

    assert!(!runtime.signals.is_cancel_requested());
    assert_eq!(runtime.steering_cancel_turn_id, None);
    assert!(runtime.snapshot_steering_presentation().waits_for_boundary);
    assert_eq!(
        runtime.take_steering_boundary(TurnId::new(41), SteeringBoundaryKind::Model, &tracer,),
        SteeringBoundaryResult::ContinueTurn(vec!["steer".to_owned()])
    );
}

#[test]
fn steering_after_compaction_settles_interrupts_the_model_immediately() {
    let tracer = Tracer::disabled();
    let mut runtime = WorkerRuntime::new();
    assert!(runtime.begin_direct_processing(TurnId::new(41)));
    let operation = runtime.begin_compaction_activity(
        Origin::Automatic,
        Some(TurnId::new(41)),
        trogonai_harness_types::UnixMillis::new(0),
    );
    runtime.run_compaction_activity(operation, Stage::Summary);
    runtime.settle_compaction_activity(
        operation,
        Feedback {
            outcome: Outcome::Succeeded,
            stage: Stage::Summary,
            ..Feedback::default()
        },
        trogonai_harness_types::UnixMillis::new(1),
    );

    runtime
        .admit_prompt_internal(prompt("steer"), true, &tracer)
        .expect("admission");

    assert!(runtime.signals.is_cancel_requested());
    assert_eq!(runtime.steering_cancel_turn_id, Some(TurnId::new(41)));
}
