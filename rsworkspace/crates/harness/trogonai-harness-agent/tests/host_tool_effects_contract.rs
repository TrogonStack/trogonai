//! Public host-tool scheduling contracts through the real registry and dispatcher.

#![allow(clippy::panic, clippy::unwrap_used)]

use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};

use async_trait::async_trait;
use futures_executor::block_on;
use trogonai_harness_agent::parallel_execution::{
    GroupKind, ParallelAdmission, ParallelToolRunner, StepConditions, ToolRunError, leading_parallel_group,
    run_bounded_read_only_calls,
};
use trogonai_harness_agent::tool_contracts::ToolExecutionResult;
use trogonai_harness_contracts::{
    AdmittedToolInvocation, ApprovalPolicy, CallPresentation, HostToolConcurrency, HostToolEffect,
    HostToolExecutionPolicy, HostToolReplayPolicy, PermissionDecision, PermissionGate, PermissionMode,
    PermissionTarget, ToolAdvertisement, ToolConcurrencyCapacity, ToolContext, ToolError, ToolOutcome, ToolRisk,
    ToolSpec,
};
use trogonai_harness_host::CancelToken;
use trogonai_harness_host::memory::{MemoryFileSystem, memory_host};
use trogonai_harness_tooling::host_tool_runtime::{HostToolDefinition, bind_result_to_call};
use trogonai_harness_tooling::{Dispatcher, HostToolExecutor, HostToolInvocation, HostToolRuntime, Registry};
use trogonai_harness_types::{SessionId, ToolActivityKind, ToolCall, ToolCallId, ToolName, ToolStatus, TurnId};

struct Yields(usize);
impl Future for Yields {
    type Output = ();
    fn poll(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<()> {
        if self.0 == 0 {
            Poll::Ready(())
        } else {
            self.0 -= 1;
            context.waker().wake_by_ref();
            Poll::Pending
        }
    }
}

#[derive(Default)]
struct Probe {
    active: AtomicUsize,
    peak: AtomicUsize,
    events: Mutex<Vec<(String, bool)>>,
    envelopes: Mutex<Vec<HostToolInvocation>>,
}

struct Active<'a>(&'a Probe, String);
impl Drop for Active<'_> {
    fn drop(&mut self) {
        self.0.active.fetch_sub(1, Ordering::SeqCst);
        self.0.events.lock().unwrap().push((self.1.clone(), false));
    }
}

#[async_trait(?Send)]
impl HostToolExecutor for Probe {
    async fn call(
        &self,
        _id: &ToolCallId,
        _name: &ToolName,
        _args: &str,
        _limit: usize,
    ) -> Result<ToolOutcome, ToolError> {
        panic!("every call must carry admitted authority");
    }

    async fn call_admitted(&self, invocation: HostToolInvocation) -> Result<ToolOutcome, ToolError> {
        let arguments: serde_json::Value = serde_json::from_str(&invocation.arguments_json).unwrap();
        let id = invocation.call_id.as_str().to_owned();
        self.envelopes.lock().unwrap().push(invocation.clone());
        let active = self.active.fetch_add(1, Ordering::SeqCst) + 1;
        self.peak.fetch_max(active, Ordering::SeqCst);
        self.events.lock().unwrap().push((id.clone(), true));
        let _active = Active(self, id.clone());
        Yields(arguments["yields"].as_u64().unwrap_or(3) as usize).await;
        if arguments["cancel"].as_bool() == Some(true) {
            invocation.cancel.cancel();
            return Err(ToolError::Cancelled);
        }
        if arguments["park"].as_bool() == Some(true) {
            futures_util::future::pending::<()>().await;
        }
        bind_result_to_call(&invocation.call_id, arguments["answered"].as_str().unwrap_or(&id))
            .map_err(|error| ToolError::Failed(error.to_string()))?;
        if arguments["fail"].as_bool() == Some(true) {
            return Err(ToolError::Failed(String::new()));
        }
        if arguments["empty"].as_bool() == Some(true) {
            return Ok(ToolOutcome::text(" ").as_error());
        }
        let mut outcome = ToolOutcome::text(format!("result:{id}"));
        if arguments["side_effect"].as_bool() == Some(true) {
            outcome.touched_paths.push("changed".into());
        }
        Ok(outcome)
    }
}

#[derive(Default)]
struct Gate(Mutex<Vec<(ToolCallId, bool)>>);
impl ToolAdvertisement for Gate {
    fn advertises(&self, _spec: &ToolSpec, _mode: PermissionMode) -> bool {
        true
    }
}
#[async_trait]
impl PermissionGate for Gate {
    async fn evaluate(
        &self,
        _spec: &ToolSpec,
        requires_approval: bool,
        arguments: &serde_json::Value,
        context: &ToolContext,
    ) -> PermissionDecision {
        self.0
            .lock()
            .unwrap()
            .push((context.call_id.clone(), requires_approval));
        if arguments["deny"].as_bool() == Some(true) {
            PermissionDecision::policy_denied("fixture denied")
        } else {
            PermissionDecision::allow("fixture approval")
        }
    }
}

fn policy(effect: HostToolEffect, capacity: Option<usize>, replay: HostToolReplayPolicy) -> HostToolExecutionPolicy {
    HostToolExecutionPolicy::new(
        effect,
        capacity.map_or(HostToolConcurrency::Serial, |value| {
            HostToolConcurrency::BoundedRead(ToolConcurrencyCapacity::new(value).unwrap())
        }),
        replay,
    )
    .unwrap()
}

fn definition(name: &str, policy: HostToolExecutionPolicy) -> HostToolDefinition {
    HostToolDefinition {
        spec: ToolSpec {
            name: ToolName::new(name).unwrap(),
            description: "Fixture".into(),
            input_schema: serde_json::json!({"type":"object"}),
            risk: if policy.effect() == HostToolEffect::ReadOnly {
                ToolRisk::ReadOnly
            } else {
                ToolRisk::Reversible
            },
            permission_target: PermissionTarget::ToolName,
            permission_category: None,
        },
        approval_policy: ApprovalPolicy::Standard,
        requires_approval: true,
        available: true,
        provider_executed: false,
        runs_in_parallel: false,
        execution_policy: policy,
        advertised: true,
        guidance: None,
        presentation: CallPresentation::new(ToolActivityKind::Command),
        file_mutation: None,
        arguments: trogonai_harness_tooling::argument_mapping::ArgumentMapping::default(),
    }
}

struct Harness {
    dispatcher: Dispatcher,
    probe: Arc<Probe>,
    gate: Arc<Gate>,
    cancel: CancelToken,
}
impl Harness {
    fn new(capacity: usize, replay: HostToolReplayPolicy) -> Self {
        let probe = Arc::new(Probe::default());
        let gate = Arc::new(Gate::default());
        let runtime = HostToolRuntime::from_definitions(
            vec![
                definition("read", policy(HostToolEffect::ReadOnly, Some(capacity), replay)),
                definition(
                    "write",
                    policy(HostToolEffect::Write, None, HostToolReplayPolicy::Never),
                ),
                definition("legacy", HostToolExecutionPolicy::default()),
            ],
            probe.clone(),
        )
        .unwrap();
        let mut registry = Registry::new();
        runtime.register_into(&mut registry).unwrap();
        Self {
            dispatcher: Dispatcher::new(registry, gate.clone()),
            probe,
            gate,
            cancel: CancelToken::new(),
        }
    }

    fn context(&self, call: &ToolCall) -> ToolContext {
        ToolContext {
            host: memory_host(MemoryFileSystem::new()),
            session_id: SessionId::new("session").unwrap(),
            call_id: call.id.clone(),
            mode: PermissionMode::Auto,
            workspace_roots: vec!["/work".into()],
            home: None,
            tool_result_store: None,
            cancel: self.cancel.clone(),
            trace_parent: None,
        }
    }

    async fn dispatch(&self, call: &ToolCall) -> trogonai_harness_tooling::DispatchOutcome {
        self.dispatch_in_turn(call, TurnId::new(7)).await
    }

    async fn dispatch_in_turn(&self, call: &ToolCall, turn_id: TurnId) -> trogonai_harness_tooling::DispatchOutcome {
        self.dispatcher
            .dispatch_with_invocation(
                call,
                &self.context(call),
                Some(AdmittedToolInvocation {
                    turn_id,
                    input_bytes: std::num::NonZeroU64::new(call.arguments_json.len() as u64).unwrap(),
                    max_result_bytes: std::num::NonZeroU64::new(1024).unwrap(),
                    deadline: None,
                }),
            )
            .await
    }

    async fn batch(&self, calls: &[ToolCall]) -> Vec<(ToolCallId, String)> {
        let mut results = Vec::new();
        let mut from = 0;
        while from < calls.len() {
            let group = leading_parallel_group(self.dispatcher.registry(), &calls[from..]);
            let length = ParallelAdmission::of(
                StepConditions {
                    awaiting_vision: false,
                    context_delta: false,
                    permission_mode: PermissionMode::Auto,
                    live_authority: false,
                },
                group.kind,
            )
            .run_length(group.len);
            if length == 0 {
                let result = self.dispatch(&calls[from]).await;
                results.push((calls[from].id.clone(), result.content));
                from += 1;
            } else {
                let run = run_bounded_read_only_calls(
                    &calls[from..from + length],
                    self,
                    Some(&self.cancel),
                    None,
                    ToolConcurrencyCapacity::new(length).unwrap(),
                )
                .await;
                for (index, attempt) in run.attempts().iter().enumerate() {
                    results.push((
                        calls[from + index].id.clone(),
                        attempt
                            .completed()
                            .map_or("cancelled".into(), |result| result.execution.model_output.clone()),
                    ));
                }
                from += length;
            }
        }
        results
    }
}
#[async_trait(?Send)]
impl ParallelToolRunner for Harness {
    async fn execute(&self, call: &ToolCall, _index: usize) -> Result<ToolExecutionResult, ToolRunError> {
        let result = self.dispatch(call).await;
        if result.status == ToolStatus::Cancelled {
            return Err(ToolRunError::Cancelled);
        }
        Ok(if result.status == ToolStatus::Success {
            ToolExecutionResult::success(result.content)
        } else {
            ToolExecutionResult::failure(result.content)
        })
    }
    fn format_error(&self, name: &ToolName, error: &ToolRunError) -> String {
        format!("{name}: {error}")
    }
}

fn call(id: &str, name: &str, arguments: serde_json::Value) -> ToolCall {
    ToolCall::local(
        ToolCallId::new(id).unwrap(),
        ToolName::new(name).unwrap(),
        arguments.to_string(),
    )
}

#[test]
fn host_writer_fences_later_reads_and_results_preserve_model_order() {
    let harness = Harness::new(2, HostToolReplayPolicy::Never);
    let calls = [
        call("slow", "read", serde_json::json!({"yields":12})),
        call("fast", "read", serde_json::json!({"yields":1})),
        call("writer", "write", serde_json::json!({})),
        call("writer-2", "write", serde_json::json!({})),
        call("after", "read", serde_json::json!({})),
        call("last", "read", serde_json::json!({})),
    ];
    let results = block_on(harness.batch(&calls));
    assert_eq!(
        results.iter().map(|(id, _)| id.as_str()).collect::<Vec<_>>(),
        ["slow", "fast", "writer", "writer-2", "after", "last"]
    );
    for (id, text) in results {
        assert_eq!(text, format!("result:{id}"));
    }
    let events = harness.probe.events.lock().unwrap();
    let position = |id: &str, started: bool| {
        events
            .iter()
            .position(|event| event == &(id.to_owned(), started))
            .unwrap()
    };
    assert!(position("fast", false) < position("slow", false));
    assert!(position("slow", false) < position("writer", true));
    assert!(position("fast", false) < position("writer", true));
    assert!(position("writer", false) < position("writer-2", true));
    assert!(position("writer-2", false) < position("after", true));
    assert!(position("writer-2", false) < position("last", true));
    assert_eq!(harness.probe.peak.load(Ordering::SeqCst), 2);
}

#[test]
fn host_read_capacity_is_measured_and_never_exceeded() {
    for capacity in [1, 2, 4, 8] {
        let harness = Harness::new(capacity, HostToolReplayPolicy::Never);
        let calls: Vec<_> = (0..19)
            .map(|index| call(&format!("c{index}"), "read", serde_json::json!({"yields":8})))
            .collect();
        let results = block_on(harness.batch(&calls));
        assert_eq!(results.len(), calls.len());
        let peak = harness.probe.peak.load(Ordering::SeqCst);
        assert_eq!(peak, capacity);
        assert_eq!(harness.probe.active.load(Ordering::SeqCst), 0);
        println!(
            "host read capacity {capacity}: measured peak {peak}, completed {} calls",
            calls.len()
        );
    }
}

#[test]
fn every_host_call_keeps_approval_and_typed_result_binding() {
    let harness = Harness::new(2, HostToolReplayPolicy::Never);
    let calls = [
        call("allowed", "read", serde_json::json!({})),
        call("denied", "read", serde_json::json!({"deny":true})),
        call("wrong", "read", serde_json::json!({"answered":"another-call"})),
    ];
    let results = block_on(harness.batch(&calls));
    assert!(results[1].1.contains("denied"));
    assert!(results[2].1.contains("expected call"));
    let decisions = harness.gate.0.lock().unwrap();
    assert_eq!(decisions.len(), 3);
    assert!(decisions.iter().all(|(_, approval)| *approval));
    let envelopes = harness.probe.envelopes.lock().unwrap();
    assert_eq!(envelopes.len(), 2);
    for envelope in envelopes.iter() {
        assert_eq!(envelope.session_id.as_str(), "session");
        assert_eq!(envelope.turn_id, TurnId::new(7));
        assert_eq!(envelope.input_bytes.get(), envelope.arguments_json.len() as u64);
        assert_eq!(envelope.max_result_bytes.get(), 1024);
        assert_eq!(envelope.workspace_ids, ["workspace-0"]);
        assert_eq!(envelope.replay_policy, HostToolReplayPolicy::Never);
    }
}

#[test]
fn cancellation_drops_active_host_calls_and_never_starts_queued_calls() {
    let harness = Harness::new(2, HostToolReplayPolicy::Never);
    let calls = [
        call("stop", "read", serde_json::json!({"cancel":true,"yields":2})),
        call("parked", "read", serde_json::json!({"park":true,"yields":0})),
        call("queued", "read", serde_json::json!({})),
    ];
    let run = block_on(run_bounded_read_only_calls(
        &calls,
        &harness,
        Some(&harness.cancel),
        None,
        ToolConcurrencyCapacity::new(2).unwrap(),
    ));
    assert!(run.attempts().iter().all(|attempt| attempt.is_cancelled()));
    assert_eq!(harness.probe.envelopes.lock().unwrap().len(), 2);
    assert_eq!(harness.probe.active.load(Ordering::SeqCst), 0);
    assert_eq!(harness.probe.peak.load(Ordering::SeqCst), 2);
    let before = Harness::new(2, HostToolReplayPolicy::Never);
    before.cancel.cancel();
    let run = block_on(run_bounded_read_only_calls(
        &calls,
        &before,
        Some(&before.cancel),
        None,
        ToolConcurrencyCapacity::new(2).unwrap(),
    ));
    assert!(run.attempts().iter().all(|attempt| attempt.is_cancelled()));
    assert!(before.probe.envelopes.lock().unwrap().is_empty());
}

#[test]
fn non_replayable_host_calls_never_rerun_after_success_failure_or_cancellation() {
    for arguments in [
        serde_json::json!({}),
        serde_json::json!({"fail":true}),
        serde_json::json!({"cancel":true}),
    ] {
        let harness = Harness::new(2, HostToolReplayPolicy::Never);
        let one = call("same", "write", arguments);
        block_on(harness.dispatch(&one));
        let mut context = harness.context(&one);
        context.cancel = CancelToken::new();
        let result = block_on(harness.dispatcher.dispatch_with_invocation(
            &one,
            &context,
            Some(AdmittedToolInvocation {
                turn_id: TurnId::new(7),
                input_bytes: std::num::NonZeroU64::new(one.arguments_json.len() as u64).unwrap(),
                max_result_bytes: std::num::NonZeroU64::new(1024).unwrap(),
                deadline: None,
            }),
        ));
        assert_eq!(result.status, ToolStatus::Denied);
        assert!(result.content.contains("inspect its effects"));
        assert_eq!(harness.probe.envelopes.lock().unwrap().len(), 1);
    }
}

#[test]
fn idempotent_reexecution_is_explicit_and_rejects_changed_input() {
    let harness = Harness::new(2, HostToolReplayPolicy::Idempotent);
    let one = call("same", "read", serde_json::json!({}));
    assert_eq!(block_on(harness.dispatch(&one)).status, ToolStatus::Success);
    assert_eq!(block_on(harness.dispatch(&one)).status, ToolStatus::Success);
    let changed = call("same", "read", serde_json::json!({"yields":1}));
    let denied = block_on(harness.dispatch(&changed));
    assert_eq!(denied.status, ToolStatus::Denied);
    assert!(denied.content.contains("different input"));
    let envelopes = harness.probe.envelopes.lock().unwrap();
    assert_eq!(envelopes.len(), 2);
    assert!(
        envelopes
            .iter()
            .all(|envelope| envelope.replay_policy == HostToolReplayPolicy::Idempotent)
    );
}

#[test]
fn legacy_host_tools_remain_serial_and_non_replayable() {
    let harness = Harness::new(4, HostToolReplayPolicy::Never);
    let calls = [
        call("first", "legacy", serde_json::json!({})),
        call("second", "legacy", serde_json::json!({})),
    ];
    assert_eq!(leading_parallel_group(harness.dispatcher.registry(), &calls).len, 0);
    block_on(harness.batch(&calls));
    assert_eq!(harness.probe.peak.load(Ordering::SeqCst), 1);
    assert!(
        harness
            .probe
            .envelopes
            .lock()
            .unwrap()
            .iter()
            .all(|envelope| envelope.replay_policy == HostToolReplayPolicy::Never)
    );
}

#[test]
fn read_only_host_results_reject_side_effects_and_explain_empty_failures() {
    let harness = Harness::new(2, HostToolReplayPolicy::Never);
    let calls = [
        call("effect", "read", serde_json::json!({"side_effect":true})),
        call("empty", "read", serde_json::json!({"empty":true})),
    ];
    let results = block_on(harness.batch(&calls));
    assert!(results[0].1.contains("side effects"));
    assert!(results[1].1.contains("Tool read failed without a message"));
}

#[test]
fn replay_ledger_turn_capacity_fails_closed_without_forgetting_started_writers() {
    let harness = Harness::new(2, HostToolReplayPolicy::Never);
    for index in 0..trogonai_harness_tooling::host_tool_runtime::MAX_RETAINED_HOST_CALLS {
        let one = call(&format!("c{index}"), "write", serde_json::json!({"yields":0}));
        assert_eq!(block_on(harness.dispatch(&one)).status, ToolStatus::Success);
    }
    let extra = call("overflow", "write", serde_json::json!({"yields":0}));
    let result = block_on(harness.dispatch(&extra));
    assert_eq!(result.status, ToolStatus::Denied);
    assert!(result.content.contains("ledger capacity"));
    let first = call("c0", "write", serde_json::json!({"yields":0}));
    let result = block_on(harness.dispatch(&first));
    assert_eq!(result.status, ToolStatus::Denied);
    assert!(result.content.contains("inspect its effects"));
    assert_eq!(
        harness.probe.envelopes.lock().unwrap().len(),
        trogonai_harness_tooling::host_tool_runtime::MAX_RETAINED_HOST_CALLS
    );
    let mut other_session = harness.context(&extra);
    other_session.session_id = SessionId::new("other-session").unwrap();
    let result = block_on(harness.dispatcher.dispatch_with_invocation(
        &extra,
        &other_session,
        Some(AdmittedToolInvocation {
            turn_id: TurnId::new(7),
            input_bytes: std::num::NonZeroU64::new(extra.arguments_json.len() as u64).unwrap(),
            max_result_bytes: std::num::NonZeroU64::new(1024).unwrap(),
            deadline: None,
        }),
    ));
    assert_eq!(result.status, ToolStatus::Success);
    assert_eq!(
        block_on(harness.dispatch_in_turn(&extra, TurnId::new(8))).status,
        ToolStatus::Success
    );
    assert_eq!(
        harness.probe.envelopes.lock().unwrap().len(),
        trogonai_harness_tooling::host_tool_runtime::MAX_RETAINED_HOST_CALLS + 2
    );
}

#[test]
fn legacy_host_calls_beyond_ledger_capacity_execute_across_many_turns() {
    let harness = Harness::new(2, HostToolReplayPolicy::Never);
    let one = call("same", "legacy", serde_json::json!({"yields":0}));
    let total = trogonai_harness_tooling::host_tool_runtime::MAX_RETAINED_HOST_CALLS + 1;
    for turn in 1..=total {
        let result = block_on(harness.dispatch_in_turn(&one, TurnId::new(turn as u64)));
        assert_eq!(result.status, ToolStatus::Success, "turn {turn}: {}", result.content);
    }
    assert_eq!(harness.probe.envelopes.lock().unwrap().len(), total);
    assert_eq!(harness.gate.0.lock().unwrap().len(), total);
}

#[test]
fn retired_turn_identities_are_rejected_even_for_idempotent_host_calls() {
    for replay in [HostToolReplayPolicy::Never, HostToolReplayPolicy::Idempotent] {
        for arguments in [
            serde_json::json!({}),
            serde_json::json!({"fail":true}),
            serde_json::json!({"cancel":true}),
        ] {
            let mut harness = Harness::new(2, replay);
            let old = call("old", "read", arguments);
            block_on(harness.dispatch_in_turn(&old, TurnId::new(1)));
            harness.cancel = CancelToken::new();
            let next = call("next", "legacy", serde_json::json!({}));
            assert_eq!(
                block_on(harness.dispatch_in_turn(&next, TurnId::new(2))).status,
                ToolStatus::Success
            );
            for stale in [old, call("unstarted", "read", serde_json::json!({}))] {
                let result = block_on(harness.dispatch_in_turn(&stale, TurnId::new(1)));
                assert_eq!(result.status, ToolStatus::Denied);
                assert!(result.content.contains("retired turn"));
            }
            assert_eq!(harness.probe.envelopes.lock().unwrap().len(), 2);
        }
    }
}

#[test]
fn active_host_calls_fence_turn_advancement_until_their_future_is_dropped() {
    let harness = Harness::new(2, HostToolReplayPolicy::Never);
    let old = call("old", "write", serde_json::json!({"yields":0,"park":true}));
    let mut active = Box::pin(harness.dispatch_in_turn(&old, TurnId::new(1)));
    let waker = futures_util::task::noop_waker();
    assert!(active.as_mut().poll(&mut Context::from_waker(&waker)).is_pending());
    let next = call("next", "write", serde_json::json!({"yields":0}));
    let result = block_on(harness.dispatch_in_turn(&next, TurnId::new(2)));
    assert_eq!(result.status, ToolStatus::Denied);
    assert!(result.content.contains("previous turn are still active"));
    let result = block_on(harness.dispatch_in_turn(&old, TurnId::new(1)));
    assert_eq!(result.status, ToolStatus::Denied);
    assert_eq!(harness.probe.envelopes.lock().unwrap().len(), 1);
    drop(active);
    assert_eq!(harness.probe.active.load(Ordering::SeqCst), 0);
    assert_eq!(
        block_on(harness.dispatch_in_turn(&next, TurnId::new(2))).status,
        ToolStatus::Success
    );
    let result = block_on(harness.dispatch_in_turn(&old, TurnId::new(1)));
    assert_eq!(result.status, ToolStatus::Denied);
    assert!(result.content.contains("retired turn"));
    assert_eq!(harness.probe.envelopes.lock().unwrap().len(), 2);
    assert_eq!(harness.probe.peak.load(Ordering::SeqCst), 1);
}

#[test]
fn host_writers_cannot_bypass_fences_through_subagent_presentation() {
    let probe = Arc::new(Probe::default());
    let mut writer = definition(
        "writer",
        policy(HostToolEffect::Write, None, HostToolReplayPolicy::Never),
    );
    writer.presentation = CallPresentation::new(ToolActivityKind::Subagent);
    let runtime = HostToolRuntime::from_definitions(vec![writer], probe).unwrap();
    let mut registry = Registry::new();
    runtime.register_into(&mut registry).unwrap();
    let calls = [
        call("first", "writer", serde_json::json!({})),
        call("second", "writer", serde_json::json!({})),
    ];
    assert_eq!(leading_parallel_group(&registry, &calls).len, 0);
}

#[test]
fn host_read_groups_keep_captured_permission_and_authority_constraints() {
    let harness = Harness::new(2, HostToolReplayPolicy::Never);
    let calls = [
        call("first", "read", serde_json::json!({})),
        call("second", "read", serde_json::json!({})),
    ];
    let group = leading_parallel_group(harness.dispatcher.registry(), &calls);
    assert_eq!(group.kind, GroupKind::BoundedRead);
    let asking = StepConditions {
        awaiting_vision: false,
        context_delta: false,
        permission_mode: PermissionMode::Ask,
        live_authority: false,
    };
    assert_eq!(
        ParallelAdmission::of(asking, group.kind).run_length(group.len),
        calls.len()
    );
    assert_eq!(
        ParallelAdmission::of(asking, GroupKind::ReadOnly).run_length(group.len),
        0
    );
    for conditions in [
        StepConditions {
            awaiting_vision: false,
            context_delta: false,
            permission_mode: PermissionMode::Auto,
            live_authority: true,
        },
        StepConditions {
            awaiting_vision: true,
            context_delta: false,
            permission_mode: PermissionMode::Auto,
            live_authority: false,
        },
        StepConditions {
            awaiting_vision: false,
            context_delta: true,
            permission_mode: PermissionMode::Auto,
            live_authority: false,
        },
    ] {
        assert_eq!(ParallelAdmission::of(conditions, group.kind).run_length(group.len), 0);
    }
}

#[test]
fn host_read_policy_rejects_mutation_and_risk_contradictions() {
    let probe = Arc::new(Probe::default());
    let read_policy = policy(HostToolEffect::ReadOnly, Some(2), HostToolReplayPolicy::Never);
    let mut risky = definition("risky", read_policy);
    risky.spec.risk = ToolRisk::Irreversible;
    assert!(HostToolRuntime::from_definitions(vec![risky], probe.clone()).is_err());
    let mut mutation = definition("mutation", read_policy);
    mutation.file_mutation = Some(trogonai_harness_tooling::HostFileMutation::Write);
    assert!(HostToolRuntime::from_definitions(vec![mutation], probe.clone()).is_err());
    let mut writer = definition(
        "writer",
        policy(HostToolEffect::Write, None, HostToolReplayPolicy::Never),
    );
    writer.spec.risk = ToolRisk::ReadOnly;
    assert!(HostToolRuntime::from_definitions(vec![writer], probe).is_err());
}
