//! Unit tests for the `hosted` module.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use futures_executor::block_on;
use trogonai_harness_contracts::hook::{
    AttentionRequiredHandler, AttentionRequiredInput, Invocation, Scope, SessionStartHandler, SessionStartInput,
};
use trogonai_harness_host::env::MapEnvironment;
use trogonai_harness_types::{StepId, ToolCallId, ToolName};

use super::*;

fn refusal(environment: &MapEnvironment) -> String {
    match select(environment) {
        Err(reason) => reason,
        Ok(_) => panic!("the launch must be refused"),
    }
}

#[test]
fn only_the_hosted_variable_selects_a_component() {
    let ambient = MapEnvironment::new()
        .with(super::super::constants::VARIABLE, "/nonexistent/ambient-hook.wasm")
        .with("HOME", "/nonexistent/home")
        .with("HERDR_SOCKET_PATH", "/tmp/herdr.sock")
        .with("HERDR_PANE_ID", "w1:p1");
    assert!(select(&ambient).expect("ambient selections are ignored").is_none());
}

#[test]
fn a_named_component_that_cannot_run_refuses_the_launch() {
    let files = tempfile::tempdir().expect("files");
    let garbage = files.path().join("garbage.wasm");
    std::fs::write(&garbage, b"not a component").expect("write");
    let empty = files.path().join("empty.wasm");
    std::fs::write(&empty, b"\0asm\x0d\0\x01\0").expect("write");
    let missing = files.path().join("missing.wasm");
    for path in ["", "  ", "relative.wasm"] {
        let reason = refusal(&MapEnvironment::new().with(HOSTED_VARIABLE, path));
        assert_eq!(
            reason,
            format!("{HOSTED_VARIABLE}: expected an absolute component path")
        );
    }
    for path in [&missing, &garbage, &empty] {
        let path = path.to_str().expect("UTF-8 path");
        let reason = refusal(&MapEnvironment::new().with(HOSTED_VARIABLE, path));
        assert!(reason.starts_with(HOSTED_VARIABLE), "{reason}");
    }
}

/// A handler that answers with a fixed action, or never answers without one.
struct Scripted {
    name: HandlerName,
    action: Option<PreToolUseAction>,
    abandoned: Arc<AtomicBool>,
}

struct SetOnDrop(Arc<AtomicBool>);

impl Drop for SetOnDrop {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

impl Hook for Scripted {
    fn name(&self) -> &HandlerName {
        &self.name
    }
}

#[async_trait]
impl PreToolUseHandler for Scripted {
    async fn run(&self, _input: PreToolUseInput) -> Result<PreToolUseAction, HandlerError> {
        let _abandoned = SetOnDrop(Arc::clone(&self.abandoned));
        match &self.action {
            Some(action) => Ok(action.clone()),
            None => std::future::pending().await,
        }
    }
}

#[async_trait]
impl SessionStartHandler for Scripted {
    async fn run(&self, _input: SessionStartInput) -> Result<(), HandlerError> {
        Ok(())
    }
}

#[async_trait]
impl AttentionRequiredHandler for Scripted {
    async fn run(&self, _input: AttentionRequiredInput) -> Result<(), HandlerError> {
        Ok(())
    }
}

fn scripted(action: Option<PreToolUseAction>) -> Arc<Scripted> {
    Arc::new(Scripted {
        name: name(),
        action,
        abandoned: Arc::default(),
    })
}

fn name() -> HandlerName {
    HandlerName::new(HOSTED_HANDLER_NAME).expect("a valid name")
}

fn runtime() -> Runtime {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .build()
        .expect("runtime")
}

fn hooks() -> HookRuntime {
    HookRuntime::new(Arc::new(Tracer::disabled()))
}

fn guarded(handler: Arc<Scripted>, runtime: &Runtime) -> HookRuntimeView {
    let mut component = hooks();
    component.register_pre_tool_use(handler).expect("registered");
    bridge(name(), component.freeze(), runtime.handle().clone())
        .expect("registered")
        .expect("handles a hosted event")
}

fn call() -> PreToolUseInput {
    PreToolUseInput {
        invocation: Invocation::new(Scope::acp("/")),
        step: StepId::new(1),
        call_id: ToolCallId::new("call").expect("call ID"),
        tool: ToolName::new("send").expect("tool name"),
        arguments_json: r#"{"to":"Ahmed","urgent":true}"#.to_owned(),
    }
}

#[test]
fn a_hook_may_allow_or_block_a_call_but_not_change_it() {
    let runtime = runtime();
    let rewrite = |arguments: &str| PreToolUseAction::Rewrite {
        arguments_json: arguments.to_owned(),
    };
    let block = |reason: &str| PreToolUseAction::Block {
        reason: reason.to_owned(),
    };
    for (answered, applied) in [
        (PreToolUseAction::Unchanged, PreToolUseAction::Unchanged),
        (
            rewrite(r#"{ "urgent": true, "to": "Ahmed" }"#),
            PreToolUseAction::Unchanged,
        ),
        (
            rewrite(r#"{"to":"Tariq","urgent":true}"#),
            block(HOSTED_REWRITE_REFUSED),
        ),
        (block("not today"), block("not today")),
    ] {
        let view = guarded(scripted(Some(answered)), &runtime);
        assert_eq!(block_on(view.run_pre_tool_use(call())).expect("answered"), applied);
    }
}

#[test]
fn an_answer_the_hook_cannot_give_fails_the_call_closed() {
    let runtime = runtime();
    let view = guarded(
        scripted(Some(PreToolUseAction::Rewrite {
            arguments_json: "[]".to_owned(),
        })),
        &runtime,
    );
    assert!(block_on(view.run_pre_tool_use(call())).is_err());
}

#[test]
fn abandoning_a_call_stops_the_hook_that_was_answering_it() {
    let runtime = runtime();
    let handler = scripted(None);
    let abandoned = Arc::clone(&handler.abandoned);
    let view = guarded(handler, &runtime);
    let pending = Box::pin(view.run_pre_tool_use(call()));
    let waited = trogonai_harness_host_native::BlockingTimer;
    block_on(async {
        let sleep = trogonai_harness_host::Timer::sleep(&waited, Duration::from_millis(100));
        let raced = futures_util::future::select(pending, sleep).await;
        assert!(matches!(raced, futures_util::future::Either::Right(_)));
    });
    let deadline = Instant::now() + Duration::from_secs(10);
    while !abandoned.load(Ordering::SeqCst) {
        assert!(Instant::now() < deadline, "the abandoned hook kept running");
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn events_a_hosted_turn_never_fires_do_not_make_a_component_useful() {
    let runtime = runtime();
    let handler = scripted(Some(PreToolUseAction::Unchanged));
    let mut component = hooks();
    component.register_session_start(handler.clone()).expect("registered");
    component.register_attention_required(handler).expect("registered");
    let view = bridge(name(), component.freeze(), runtime.handle().clone()).expect("registered");
    assert!(view.is_none());
}
