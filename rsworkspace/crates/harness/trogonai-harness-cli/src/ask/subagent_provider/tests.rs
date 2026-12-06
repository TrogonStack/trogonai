//! Unit tests for the `ask::subagent_provider` module.

use std::path::PathBuf;
use std::pin::Pin;
use std::rc::Rc;

use futures_executor::block_on;
use trogonai_harness_host::memory::OfflineTransport;
use trogonai_harness_subagent::Outcome;
use trogonai_harness_subagent::SubagentProvider;
use trogonai_harness_subagent::command::{Command, InspectCommand, InspectInput, InspectSection};
use trogonai_harness_subagent::outcome::OutcomeReport;
use trogonai_harness_types::config::ReasoningEffort;
use trogonai_harness_types::{SubagentStatus, ToolCall, ToolCallId, ToolLifecycleId, ToolName, TurnId};

use crate::ask::run::{AskContext, ProcessQueuedPromptError, ProcessQueuedPromptFn};
use crate::ask::subagent_host::SubagentHostBundle;
use crate::ask::test_fixtures::{TestAskConfigDeps, test_prompt_run_deps_with_process, test_save_under_memory_home};

use super::*;

fn sample_status() -> SubagentStatus {
    SubagentStatus {
        session_title: Some("child".into()),
        model: "openai/gpt-5".into(),
        effort: ReasoningEffort::Auto,
        input_tokens: 4_000,
        context_window: Some(100_000),
    }
}

fn subagent_call() -> ToolCall {
    ToolCall::local(
        ToolCallId::new("q-call").expect("a tool call id"),
        ToolName::new("subagent").expect("a tool name"),
        r#"{"action":"run","task":"review the diff"}"#.into(),
    )
}

fn inspect_command(child_id: &str) -> Command {
    Command::Inspect(
        InspectCommand::validated(InspectInput {
            id: Some(child_id.to_owned()),
            sections: vec![InspectSection::Status],
            ..InspectInput::default()
        })
        .expect("a valid inspect command"),
    )
}

fn refused_code(outcome: &Outcome) -> Option<&str> {
    match &outcome.report {
        OutcomeReport::Refused { code, .. } => Some(code.as_str()),
        OutcomeReport::Reached { .. } => None,
    }
}

fn with_persisted_ask_context<Body, Out>(body: Body) -> Out
where
    Body: FnOnce(&mut AskContext<'_, OfflineTransport>) -> Out,
{
    let config_deps = TestAskConfigDeps::new();
    let credential_resolver = config_deps.credential_resolver();
    let cfg = config_deps.config(&credential_resolver);
    let process: ProcessQueuedPromptFn<OfflineTransport> =
        Rc::new(|_ctx, _sink, _lifecycle, _runtime_config, _prompt| {
            Box::pin(async { Ok(()) })
                as Pin<Box<dyn std::future::Future<Output = Result<(), ProcessQueuedPromptError>>>>
        });
    let mut deps = test_prompt_run_deps_with_process(process);
    test_save_under_memory_home(&mut deps);
    let mut ctx = AskContext::new(cfg, deps, PathBuf::from("/w"));
    block_on(ctx.initialize_session_stores()).expect("session stores open");
    body(&mut ctx)
}

fn installed_host<'ctx>(ctx: &'ctx AskContext<'_, OfflineTransport>) -> &'ctx SubagentHostBundle {
    ctx.subagent_host.as_deref().expect("a host bundle was installed")
}

fn lifecycle(call_id: &ToolCallId) -> ToolLifecycleId {
    ToolLifecycleId::new(TurnId::new(1), call_id.clone())
}

fn named_call(id: &str, task: &str) -> ToolCall {
    ToolCall::local(
        ToolCallId::new(id).expect("a tool call id"),
        ToolName::new("subagent").expect("a tool name"),
        format!(r#"{{"action":"run","task":"{task}"}}"#),
    )
}

#[test]
fn an_unbound_provider_refuses_with_host_unavailable() {
    let provider = AskSubagentProvider::<OfflineTransport>::new();
    let outcome = block_on(provider.execute(
        &inspect_command("missing-child"),
        &ToolCallId::new("q-call").expect("a tool call id"),
        None,
    ));

    assert_eq!(refused_code(&outcome), Some("host_unavailable"));
}

#[test]
fn installing_a_host_bundle_succeeds_when_the_store_is_open() {
    with_persisted_ask_context(|ctx| {
        assert!(ctx.subagent_host.is_some(), "a host bundle was installed");
    });
}

#[test]
fn bind_invocation_starts_with_no_completion() {
    with_persisted_ask_context(|_ctx| {
        let provider = AskSubagentProvider::<OfflineTransport>::new();
        provider.bind_turn();
        let call = subagent_call();
        let invocation = provider.bind_invocation(&call, lifecycle(&call.id));
        assert!(invocation.take_completion().is_none());
    });
}

#[test]
fn dropping_an_invocation_forgets_its_completion() {
    with_persisted_ask_context(|_ctx| {
        let provider = AskSubagentProvider::<OfflineTransport>::new();
        provider.bind_turn();
        let call = subagent_call();
        let invocation = provider.bind_invocation(&call, lifecycle(&call.id));
        provider.slot.invocation.note_completion(&call.id, sample_status());
        drop(invocation);
        assert!(provider.take_completion(&call.id).is_none());
        assert!(!provider.slot.invocation.is_bound(&call.id));
    });
}

#[test]
fn clear_turn_unbinds_the_host() {
    with_persisted_ask_context(|_ctx| {
        let provider = AskSubagentProvider::<OfflineTransport>::new();
        provider.bind_turn();
        let call_id = ToolCallId::new("z-call").expect("a tool call id");
        let _invocation = provider.bind_invocation(&named_call("z-call", "inspect"), lifecycle(&call_id));
        provider.clear_turn();
        let outcome = block_on(provider.execute(&inspect_command("missing-child"), &call_id, None));
        assert_eq!(refused_code(&outcome), Some("host_unavailable"));
    });
}

#[test]
fn a_call_the_executor_never_bound_is_refused() {
    with_persisted_ask_context(|_ctx| {
        let provider = AskSubagentProvider::<OfflineTransport>::new();
        provider.bind_turn();
        let outcome = block_on(provider.execute(
            &inspect_command("00000000-0000-4000-8000-000000000099"),
            &ToolCallId::new("call-unbound").expect("a tool call id"),
            None,
        ));
        assert_eq!(refused_code(&outcome), Some("host_unavailable"));
    });
}

#[test]
fn bound_host_inspect_reaches_the_child_store() {
    with_persisted_ask_context(|ctx| {
        let (outcome, _completion) = block_on(installed_host(ctx).execute(
            ctx,
            &inspect_command("00000000-0000-4000-8000-000000000002"),
            &ToolCallId::new("call-3").expect("a tool call id"),
            None,
            None,
        ));
        assert_ne!(refused_code(&outcome), Some("host_unavailable"));
    });
}

#[test]
fn clear_turn_clears_a_pending_invocation_binding() {
    with_persisted_ask_context(|_ctx| {
        let provider = AskSubagentProvider::<OfflineTransport>::new();
        provider.bind_turn();
        let call = subagent_call();
        let invocation = provider.bind_invocation(&call, lifecycle(&call.id));
        provider.clear_turn();
        assert!(invocation.take_completion().is_none());
        assert!(!provider.slot.invocation.is_bound(&call.id));
    });
}

#[test]
fn provider_execute_inspect_reaches_the_child_store() {
    with_persisted_ask_context(|ctx| {
        let provider = AskSubagentProvider::<OfflineTransport>::new();
        provider.bind_turn();
        let call = named_call("call-provider", "inspect");
        let mut invocation = provider.bind_invocation(&call, lifecycle(&call.id));
        let outcome = block_on(invocation.serve_while(
            ctx,
            provider.execute(&inspect_command("00000000-0000-4000-8000-000000000099"), &call.id, None),
        ));
        assert_ne!(refused_code(&outcome), Some("host_unavailable"));
    });
}

#[test]
fn two_concurrently_bound_calls_keep_separate_completion_status() {
    with_persisted_ask_context(|_ctx| {
        let provider = AskSubagentProvider::<OfflineTransport>::new();
        provider.bind_turn();
        let fast_call = named_call("call-fast", "fast review");
        let slow_call = named_call("call-slow", "slow review");
        let fast = provider.bind_invocation(&fast_call, lifecycle(&fast_call.id));
        let slow = provider.bind_invocation(&slow_call, lifecycle(&slow_call.id));

        provider.slot.invocation.note_completion(&fast_call.id, sample_status());
        assert_eq!(fast.take_completion().as_ref(), Some(&sample_status()));
        assert!(
            slow.take_completion().is_none(),
            "the slow sibling's completion is untouched by the fast sibling's"
        );

        drop(fast);
        assert!(
            provider.slot.invocation.is_bound(&slow_call.id),
            "releasing the fast call must not release the slow sibling"
        );
        drop(slow);
    });
}
