use std::path::Path;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use futures_executor::block_on;
use trogonai_harness_config::Limits as ContextLimits;
use trogonai_harness_contracts::{
    HandlerError, HandlerName, Hook, PermissionMode, PreToolUseAction, PreToolUseHandler, PreToolUseInput, Scope,
    VisionMode,
};
use trogonai_harness_host::Tracer;
use trogonai_harness_host::memory::MemoryFileSystem;
use trogonai_harness_tooling::{HookRuntime, HookRuntimeView};
use trogonai_harness_types::result::ToolOutcomeKind;
use trogonai_harness_types::{Message, ModelId, ToolCallId, ToolLifecycleEvent, ToolName};

use super::*;
use crate::context_contract::{
    ContextProvider, InitialContextInput, LaterContextInput, ProviderContext, StaticContextInput, TransientContextInput,
};
use crate::lifecycle::PreparedToolBlockKind;
use crate::tool_batch::tests::{Rows, call, markers, preparation, registry, rows};
use crate::tool_preparation::tests::{configured, workspace};
use crate::tool_preparation::{NoClassification, PreparedCalls};
use crate::vision::VisionRoute;

/// A handler that stops the turn the moment it is shown a named call.
struct StopsAt {
    name: HandlerName,
    stop_on: String,
    cancel: CancelToken,
    seen: Mutex<Vec<String>>,
}

impl StopsAt {
    fn new(stop_on: &str, cancel: &CancelToken) -> Arc<Self> {
        Arc::new(Self {
            name: HandlerName::new("stops-at").expect("a usable handler name"),
            stop_on: stop_on.to_owned(),
            cancel: cancel.clone(),
            seen: Mutex::new(Vec::new()),
        })
    }

    fn offered(&self) -> Vec<String> {
        self.seen.lock().expect("an unpoisoned log").clone()
    }
}

impl Hook for StopsAt {
    fn name(&self) -> &HandlerName {
        &self.name
    }
}

#[async_trait]
impl PreToolUseHandler for StopsAt {
    async fn run(&self, input: PreToolUseInput) -> Result<PreToolUseAction, HandlerError> {
        let id = input.call_id.as_str().to_owned();
        if id == self.stop_on {
            self.cancel.cancel();
        }
        self.seen.lock().expect("an unpoisoned log").push(id);
        Ok(PreToolUseAction::Unchanged)
    }
}

fn an_attempt(mode: VisionMode, route: VisionRoute) -> SettledAttempt {
    SettledAttempt {
        request_messages: vec![Message::user("look at this")],
        recovery_source_messages: Vec::new(),
        model: ModelId::new("a-model").expect("a usable model id"),
        vision_route: route,
        vision_mode: mode,
        recovery_strategy: None,
    }
}

fn a_vision_call(id: &str, arguments_json: &str) -> ToolCall {
    ToolCall::local(
        ToolCallId::new(id).expect("a static call id"),
        ToolName::new("vision").expect("a static tool name"),
        arguments_json.to_owned(),
    )
}

fn endings(sink: &Rows) -> Vec<ToolOutcomeKind> {
    sink.events
        .lock()
        .expect("no panic held the rows")
        .iter()
        .filter_map(|event| match event {
            ToolLifecycleEvent::Terminal(finished) => Some(finished.outcome.kind),
            _ => None,
        })
        .collect()
}

fn prepared(
    view: &HookRuntimeView,
    cancel: &CancelToken,
    sink: &Rows,
    attempt: &SettledAttempt,
    calls: &[ToolCall],
) -> StepCalls {
    let scope = Scope::interactive("/workspace");
    let lifecycle = LifecycleContext::new(view, &scope);
    let registry = registry();
    let styles = markers();
    let rows = rows(sink, &registry, &styles);
    let mut statuses = ProvisionalToolStatuses::new();
    block_on(prepare_step_calls(
        StepPreparationSeams {
            lifecycle: &lifecycle,
            cancel,
            statuses: &mut statuses,
            rows: &rows,
            output: preparation(),
            turn: TurnId::new(7),
            step: StepId::new(2),
        },
        attempt,
        calls,
    ))
    .expect("a sink that accepts everything")
}

fn no_handlers() -> HookRuntimeView {
    HookRuntime::new(Arc::new(Tracer::disabled())).freeze()
}

#[test]
fn every_call_the_model_asked_for_comes_back_in_the_order_it_asked() {
    let view = no_handlers();
    let cancel = CancelToken::new();
    let sink = Rows::default();
    let calls = [call("a-call", "read_file"), call("b-call", "write_file")];

    let StepCalls::Prepared(ready) = prepared(
        &view,
        &cancel,
        &sink,
        &an_attempt(VisionMode::Unavailable, VisionRoute::NativeImages),
        &calls,
    ) else {
        panic!("nothing stopped this step");
    };

    let names: Vec<&str> = ready.iter().map(|one| one.call().id.as_str()).collect();
    assert_eq!(names, vec!["a-call", "b-call"]);
    assert!(ready.iter().all(|one| one.blocked_kind().is_none()));
}

#[test]
fn a_turn_still_owed_a_look_refuses_everything_but_vision() {
    let view = no_handlers();
    let cancel = CancelToken::new();
    let sink = Rows::default();
    let calls = [
        call("a-call", "read_file"),
        a_vision_call("b-call", r#"{"paths":["a.png"]}"#),
    ];

    let StepCalls::Prepared(ready) = prepared(
        &view,
        &cancel,
        &sink,
        &an_attempt(VisionMode::Required, VisionRoute::TextOnly),
        &calls,
    ) else {
        panic!("nothing stopped this step");
    };

    assert_eq!(ready[0].blocked_kind(), Some(PreparedToolBlockKind::RequiredVision));
    assert_eq!(ready[1].blocked_kind(), None);
}

#[test]
fn a_look_the_provider_is_already_getting_is_refused_before_a_handler_sees_it() {
    let view = no_handlers();
    let cancel = CancelToken::new();
    let sink = Rows::default();
    let calls = [a_vision_call("a-call", r#"{"image_ids":[0]}"#)];

    let StepCalls::Prepared(ready) = prepared(
        &view,
        &cancel,
        &sink,
        &an_attempt(VisionMode::Unavailable, VisionRoute::NativeImages),
        &calls,
    ) else {
        panic!("nothing stopped this step");
    };

    assert_eq!(ready[0].blocked_kind(), Some(PreparedToolBlockKind::RouteUnavailable));
}

#[test]
fn a_refused_call_is_never_offered_to_a_handler() {
    let cancel = CancelToken::new();
    let handler = StopsAt::new("nothing", &cancel);
    let mut runtime = HookRuntime::new(Arc::new(Tracer::disabled()));
    runtime
        .register_pre_tool_use(handler.clone())
        .expect("a free handler name");
    let view = runtime.freeze();
    let sink = Rows::default();
    let calls = [
        call("a-call", "read_file"),
        a_vision_call("b-call", r#"{"paths":["a.png"]}"#),
    ];

    prepared(
        &view,
        &cancel,
        &sink,
        &an_attempt(VisionMode::Required, VisionRoute::TextOnly),
        &calls,
    );

    assert_eq!(handler.offered(), vec!["b-call".to_owned()]);
}

#[test]
fn a_step_stopped_partway_closes_the_rows_of_what_it_had_and_of_what_it_had_not() {
    let cancel = CancelToken::new();
    let handler = StopsAt::new("b-call", &cancel);
    let mut runtime = HookRuntime::new(Arc::new(Tracer::disabled()));
    runtime.register_pre_tool_use(handler).expect("a free handler name");
    let view = runtime.freeze();
    let sink = Rows::default();
    let calls = [
        call("a-call", "read_file"),
        call("b-call", "write_file"),
        call("call_c", "edit_file"),
    ];

    let StepCalls::Stopped(stopped_on) = prepared(
        &view,
        &cancel,
        &sink,
        &an_attempt(VisionMode::Unavailable, VisionRoute::NativeImages),
        &calls,
    ) else {
        panic!("a person stopped this step");
    };

    assert_eq!(stopped_on.id.as_str(), "b-call");
    assert_eq!(
        endings(&sink),
        vec![
            ToolOutcomeKind::Cancelled,
            ToolOutcomeKind::Cancelled,
            ToolOutcomeKind::Cancelled
        ]
    );
}

#[test]
fn a_step_stopped_before_it_started_leaves_nothing_for_the_handlers() {
    let cancel = CancelToken::new();
    cancel.cancel();
    let handler = StopsAt::new("nothing", &cancel);
    let mut runtime = HookRuntime::new(Arc::new(Tracer::disabled()));
    runtime
        .register_pre_tool_use(handler.clone())
        .expect("a free handler name");
    let view = runtime.freeze();
    let sink = Rows::default();
    let calls = [call("a-call", "read_file"), call("b-call", "write_file")];

    let StepCalls::Stopped(stopped_on) = prepared(
        &view,
        &cancel,
        &sink,
        &an_attempt(VisionMode::Unavailable, VisionRoute::NativeImages),
        &calls,
    ) else {
        panic!("a person stopped this step");
    };

    assert_eq!(stopped_on.id.as_str(), "a-call");
    assert_eq!(endings(&sink).len(), 2);
}

#[test]
fn a_step_that_asked_for_nothing_prepares_nothing() {
    let view = no_handlers();
    let cancel = CancelToken::new();
    let sink = Rows::default();

    let StepCalls::Prepared(ready) = prepared(
        &view,
        &cancel,
        &sink,
        &an_attempt(VisionMode::Unavailable, VisionRoute::NativeImages),
        &[],
    ) else {
        panic!("nothing stopped this step");
    };

    assert!(ready.is_empty());
    assert!(endings(&sink).is_empty());
}

/// A project whose rules for a directory are read once and then known.
#[derive(Debug)]
struct RulesFor {
    notice: Option<String>,
}

#[async_trait]
impl ContextProvider for RulesFor {
    fn id(&self) -> &str {
        "rules"
    }

    async fn gather_project_context(&self, _input: &InitialContextInput<'_>) -> ProviderContext {
        ProviderContext::default()
    }

    async fn select_applicable_project_context(&self, input: &LaterContextInput<'_>) -> ProviderContext {
        let known = input.delivered_sources.iter().any(|one| one == "AGENTS.md");
        if known || input.targets.is_empty() {
            return ProviderContext::default();
        }
        ProviderContext {
            rule_reports: Vec::new(),
            unavailable_sources: Vec::new(),
            source_stamps: Vec::new(),
            content: Some("the rules for this project".to_owned()),
            delivered_sources: vec!["AGENTS.md".to_owned()],
            evaluated_endpoints: vec!["/w".to_owned()],
            notices: self.notice.clone().into_iter().collect(),
            delivery: None,
        }
    }

    fn append_static(&self, _input: &StaticContextInput<'_>, _messages: &mut Vec<Message>) {}

    async fn append_transient(&self, _input: &TransientContextInput<'_>, _messages: &mut Vec<Message>) {}
}

/// A place notices go, which may stop the turn the moment one arrives.
struct Notices {
    seen: Mutex<Vec<String>>,
    cancel: Option<CancelToken>,
}

impl Notices {
    fn listening() -> Self {
        Self {
            seen: Mutex::new(Vec::new()),
            cancel: None,
        }
    }

    fn stopping(cancel: &CancelToken) -> Self {
        Self {
            seen: Mutex::new(Vec::new()),
            cancel: Some(cancel.clone()),
        }
    }

    fn written(&self) -> Vec<String> {
        self.seen.lock().expect("an unpoisoned log").clone()
    }
}

#[async_trait(?Send)]
impl NoticeSink for Notices {
    async fn push_system(&self, text: &str) {
        self.seen.lock().expect("an unpoisoned log").push(text.to_owned());
        if let Some(cancel) = &self.cancel {
            cancel.cancel();
        }
    }
}

/// What one run of the gate is asked, and what it left behind.
struct Gate {
    enabled: bool,
    notice: Option<String>,
    delivery_state: DeliveryState,
    stable_prefix: Vec<Message>,
}

impl Gate {
    fn open() -> Self {
        Self {
            enabled: true,
            notice: None,
            delivery_state: DeliveryState::default(),
            stable_prefix: Vec::new(),
        }
    }

    fn run(
        &mut self,
        cancel: &CancelToken,
        notices: &Notices,
        sink: &Rows,
        prepared: &[PreparedToolCall],
    ) -> Result<StepContext, ContextGateError> {
        let context = ContextRegistry::new(Arc::new(RulesFor {
            notice: self.notice.clone(),
        }));
        let limits = ContextLimits::default();
        let describing = registry();
        let styles = markers();
        let rows = rows(sink, &describing, &styles);
        let mut statuses = ProvisionalToolStatuses::new();
        let tracer = Tracer::disabled();
        let files = workspace();
        configured(&files, &[], &NoClassification, cancel, |config| {
            block_on(deliver_step_context(
                StepContextSeams {
                    enabled: self.enabled,
                    context: &context,
                    scope: ContextScope {
                        turn: crate::context_contract::ContextTurnId::scoped("step-gate-test", 1),
                        workspace_root: Path::new("/w"),
                        access_scope: None,
                        context_limits: &limits,
                    },
                    delivery_state: &mut self.delivery_state,
                    stable_prefix: &mut self.stable_prefix,
                    notices,
                    statuses: &mut statuses,
                    rows: &rows,
                    output: preparation(),
                    tracer: &tracer,
                    telemetry: None,
                    trace_context: trogonai_harness_host::TraceContext::new(),
                },
                config,
                prepared,
            ))
        })
    }
}

fn a_read(id: &str, path: &str) -> PreparedToolCall {
    PreparedToolCall::Ready(ToolCall::local(
        ToolCallId::new(id).expect("a static call id"),
        ToolName::new("read_file").expect("a static tool name"),
        format!(r#"{{"path":"{path}"}}"#),
    ))
}

fn a_peek(id: &str, path: &str) -> ToolCall {
    ToolCall::local(
        ToolCallId::new(id).expect("a static call id"),
        ToolName::new("peek_file").expect("a static tool name"),
        format!(r#"{{"path":"{path}"}}"#),
    )
}

fn a_write(id: &str, path: &str) -> ToolCall {
    ToolCall::local(
        ToolCallId::new(id).expect("a static call id"),
        ToolName::new("write_file").expect("a static tool name"),
        format!(r#"{{"path":"{path}","content":"x"}}"#),
    )
}

fn unconstrained() -> StepConditions {
    StepConditions {
        awaiting_vision: false,
        context_delta: false,
        permission_mode: PermissionMode::Auto,
        live_authority: false,
    }
}

/// Classifies a step's calls, then asks how long a run starting at one is.
fn run_length(conditions: StepConditions, calls: &[ToolCall], from: usize, moved: Option<&MemoryFileSystem>) -> usize {
    let cancel = CancelToken::new();
    let prepared = configured(&workspace(), &[], &NoClassification, &cancel, |config| {
        let mut prepared = PreparedCalls::of(calls.len());
        for (index, one) in calls.iter().enumerate() {
            block_on(prepared.prepare(index, one, config)).expect("the call is classified");
        }
        prepared
    });
    let files = moved.cloned().unwrap_or_else(workspace);
    configured(&files, &[], &NoClassification, &cancel, |config| {
        block_on(parallel_run_length(conditions, &prepared, calls, from, config))
    })
}

#[test]
fn a_run_of_reads_the_turn_may_make_at_once_is_as_long_as_they_are() {
    let calls = vec![a_peek("a-call", "/w/note.txt"), a_peek("b-call", "/w/src/lib.rs")];

    assert_eq!(run_length(unconstrained(), &calls, 0, None), 2);
}

#[test]
fn a_single_read_is_not_a_run() {
    let calls = vec![a_peek("a-call", "/w/note.txt")];

    assert_eq!(run_length(unconstrained(), &calls, 0, None), 0);
}

#[test]
fn a_step_that_stops_to_ask_makes_no_run() {
    let calls = vec![a_peek("a-call", "/w/note.txt"), a_peek("b-call", "/w/src/lib.rs")];
    let asking = StepConditions {
        permission_mode: PermissionMode::Ask,
        ..unconstrained()
    };

    assert_eq!(run_length(asking, &calls, 0, None), 0);
}

fn a_child(id: &str, task: &str) -> ToolCall {
    ToolCall::local(
        ToolCallId::new(id).expect("a static call id"),
        ToolName::new("subagent").expect("a static tool name"),
        format!(r#"{{"action":"run","task":"{task}"}}"#),
    )
}

#[test]
fn a_step_that_stops_to_ask_still_runs_its_leading_subagents_together() {
    let calls = vec![
        a_child("a-call", "audit storage"),
        a_child("b-call", "inspect auth"),
        a_peek("call_c", "/w/note.txt"),
    ];
    let asking = StepConditions {
        permission_mode: PermissionMode::Ask,
        ..unconstrained()
    };

    assert_eq!(run_length(asking, &calls, 0, None), 2);
    assert_eq!(run_length(unconstrained(), &calls, 0, None), 2);
}

#[test]
fn subagents_a_live_authority_decides_for_run_one_at_a_time() {
    let calls = vec![a_child("a-call", "audit storage"), a_child("b-call", "inspect auth")];
    let decided = StepConditions {
        live_authority: true,
        ..unconstrained()
    };

    assert_eq!(run_length(decided, &calls, 0, None), 0);
}

#[test]
fn a_run_starting_partway_through_a_step_counts_from_there() {
    let calls = vec![
        a_write("a-call", "/w/note.txt"),
        a_peek("b-call", "/w/note.txt"),
        a_peek("call_c", "/w/src/lib.rs"),
    ];

    assert_eq!(run_length(unconstrained(), &calls, 0, None), 0);
    assert_eq!(run_length(unconstrained(), &calls, 1, None), 2);
}

#[test]
fn entries_that_moved_since_they_were_classified_call_the_run_off() {
    let calls = vec![a_peek("a-call", "/w/note.txt"), a_peek("b-call", "/w/src/lib.rs")];
    let moved = MemoryFileSystem::new()
        .with_file("/w/note.txt", "before")
        .with_directory("/w/src/lib.rs")
        .with_file("/w/src/lib.rs/inner", "");

    assert_eq!(run_length(unconstrained(), &calls, 0, Some(&moved)), 0);
}

fn delivered_context(outcome: StepContext) -> DeliveredContext {
    match outcome {
        StepContext::Delivered(delivered) => delivered,
        StepContext::Stopped(_) => panic!("nothing stopped this step"),
    }
}

#[test]
fn a_build_that_gathers_no_project_rules_classifies_nothing() {
    let cancel = CancelToken::new();
    let notices = Notices::listening();
    let sink = Rows::default();
    let mut gate = Gate {
        enabled: false,
        ..Gate::open()
    };

    let outcome = gate
        .run(&cancel, &notices, &sink, &[a_read("a-call", "/w/note.txt")])
        .expect("a gate that settles");

    let delivered = delivered_context(outcome);
    assert!(delivered.preparations().get(0).is_none());
    assert!(!delivered.waits(0));
    assert!(!delivered.delivered_anything());
    assert!(gate.stable_prefix.is_empty());
}

#[test]
fn a_call_about_a_file_nobody_has_read_the_rules_for_waits_for_them() {
    let cancel = CancelToken::new();
    let notices = Notices::listening();
    let sink = Rows::default();
    let mut gate = Gate::open();

    let outcome = gate
        .run(
            &cancel,
            &notices,
            &sink,
            &[PreparedToolCall::Ready(a_write("a-call", "/w/note.txt"))],
        )
        .expect("a gate that settles");

    let delivered = delivered_context(outcome);
    assert!(delivered.waits(0));
    assert!(delivered.delivered_anything());
    assert!(gate.stable_prefix.is_empty());
    assert_eq!(gate.delivery_state.pending_notes[0].text, "the rules for this project");
    assert_eq!(gate.delivery_state.delivered_sources, vec!["AGENTS.md"]);
}

#[test]
fn a_call_that_only_reads_runs_even_about_a_file_whose_rules_are_new() {
    let cancel = CancelToken::new();
    let notices = Notices::listening();
    let sink = Rows::default();
    let mut gate = Gate::open();

    // The registry's read_file runs by itself, as a component-served read
    // does, yet it still only reads, so the new rules travel with its result.
    let outcome = gate
        .run(&cancel, &notices, &sink, &[a_read("a-call", "/w/note.txt")])
        .expect("a gate that settles");

    let delivered = delivered_context(outcome);
    assert!(!delivered.waits(0));
    assert!(delivered.delivered_anything());
}

#[test]
fn a_call_about_rules_the_model_has_already_read_runs_as_it_stands() {
    let cancel = CancelToken::new();
    let notices = Notices::listening();
    let sink = Rows::default();
    let mut gate = Gate {
        delivery_state: DeliveryState {
            pending_notes: Vec::new(),
            delivered_revisions: Vec::new(),
            prior_revisions: Vec::new(),
            delivered_sources: vec!["AGENTS.md".to_owned()],
            evaluated_endpoints: Vec::new(),
        },
        ..Gate::open()
    };

    let outcome = gate
        .run(&cancel, &notices, &sink, &[a_read("a-call", "/w/note.txt")])
        .expect("a gate that settles");

    assert!(!delivered_context(outcome).waits(0));
    assert!(gate.stable_prefix.is_empty());
}

#[test]
fn what_the_gathering_had_to_say_is_put_in_front_of_the_person() {
    let cancel = CancelToken::new();
    let notices = Notices::listening();
    let sink = Rows::default();
    let mut gate = Gate {
        notice: Some("some rules were too large to include".to_owned()),
        ..Gate::open()
    };

    gate.run(&cancel, &notices, &sink, &[a_read("a-call", "/w/note.txt")])
        .expect("a gate that settles");

    assert_eq!(
        notices.written(),
        vec!["some rules were too large to include".to_owned()]
    );
}

#[test]
fn a_call_the_turn_already_refused_is_never_classified() {
    let cancel = CancelToken::new();
    let notices = Notices::listening();
    let sink = Rows::default();
    let mut gate = Gate::open();
    let refused = PreparedToolCall::blocked(
        call("a-call", "read_file"),
        PreparedToolBlockKind::LifecycleBlock,
        "a hook said no".to_owned(),
    );

    let outcome = gate
        .run(&cancel, &notices, &sink, &[refused, a_read("b-call", "/w/note.txt")])
        .expect("a gate that settles");

    let delivered = delivered_context(outcome);
    assert!(delivered.preparations().get(0).is_none());
    assert!(delivered.preparations().get(1).is_some());
}

#[test]
fn a_step_stopped_before_its_calls_were_classified_closes_the_rows_it_had() {
    let cancel = CancelToken::new();
    cancel.cancel();
    let notices = Notices::listening();
    let sink = Rows::default();
    let mut gate = Gate::open();

    let outcome = gate
        .run(
            &cancel,
            &notices,
            &sink,
            &[a_read("a-call", "/w/note.txt"), a_read("b-call", "/w/note.txt")],
        )
        .expect("a gate that settles");

    let StepContext::Stopped(stopped_on) = outcome else {
        panic!("a person stopped this step");
    };
    assert_eq!(stopped_on.id.as_str(), "a-call");
    assert_eq!(endings(&sink).len(), 2);
}

#[test]
fn a_turn_stopped_while_the_rules_were_read_names_the_call_they_were_read_for() {
    let cancel = CancelToken::new();
    let notices = Notices::stopping(&cancel);
    let sink = Rows::default();
    let mut gate = Gate {
        notice: Some("some rules were too large to include".to_owned()),
        ..Gate::open()
    };

    let outcome = gate
        .run(&cancel, &notices, &sink, &[a_read("a-call", "/w/note.txt")])
        .expect("a gate that settles");

    let StepContext::Stopped(stopped_on) = outcome else {
        panic!("a person stopped this step");
    };
    assert_eq!(stopped_on.id.as_str(), "a-call");
    assert!(gate.stable_prefix.is_empty());
}
