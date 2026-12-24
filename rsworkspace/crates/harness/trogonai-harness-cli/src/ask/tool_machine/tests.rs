//! Unit tests for the `ask::tool_machine` module.

use std::path::PathBuf;
use std::pin::Pin;
use std::rc::Rc;
use std::time::Duration;

use trogonai_harness_contracts::{DenialReason, PermissionDecision, Tool, ToolSpec};
use trogonai_harness_host::memory::{FixedClock, OfflineTransport};
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_session::NativeWritableSession;
use trogonai_harness_types::{ModelId, SessionId, ToolCallId, ToolName, UnixMillis};

use super::*;
use crate::ask::run::{self, AskContext, ProcessQueuedPromptFn};
use crate::ask::test_fixtures::{TestAskConfigDeps, test_prompt_run_deps_with_process};
use trogonai_harness_tooling::command_admission::{
    AdmissionFingerprint, CommandContext, CommandExecutionAuthority, ShellAuthorizationSource,
};

async fn unreachable_process_queued_prompt() -> Result<(), run::ProcessQueuedPromptError> {
    unreachable!("this test never runs a prompt turn")
}

/// An [`AskContext`] with no writable session open yet, the same shape
/// `with_ask_context` in `tool_permission.rs` builds, kept local here
/// rather than shared because that one is private to its own module.
fn with_ask_context<Body, Out>(body: Body) -> Out
where
    Body: FnOnce(&mut AskContext<'_, OfflineTransport>) -> Out,
{
    let config_deps = TestAskConfigDeps::new();
    let credential_resolver = config_deps.credential_resolver();
    let cfg = config_deps.config(&credential_resolver);
    let process: ProcessQueuedPromptFn<OfflineTransport> =
        Rc::new(|_ctx, _sink, _lifecycle, _runtime_config, _prompt| {
            Box::pin(unreachable_process_queued_prompt())
                as Pin<Box<dyn std::future::Future<Output = Result<(), run::ProcessQueuedPromptError>>>>
        });
    let deps = test_prompt_run_deps_with_process(process);
    let mut ctx = AskContext::new(cfg, deps, PathBuf::from("/w"));
    body(&mut ctx)
}

/// Opens a real in-memory writable session on `ctx`, installing a child
/// capability the way `trogonai_harness_session::start::start_writable_session`
/// installs one for a production session start -- unlike every other
/// `start_writable_session` double already in `ask/run.rs`'s own tests,
/// which call the lower-level `SessionsRoot::start_writable_session` and
/// so never exercise this. [`AskContext::tool_machine`] needs the
/// capability this leaves behind to build anything from
/// [`Self::tool_result_store`].
fn open_writable_session(ctx: &AskContext<'_, OfflineTransport>) {
    #[derive(Debug)]
    struct NoMigration;

    #[async_trait::async_trait]
    impl trogonai_harness_session::migration::MigrationSettings for NoMigration {
        async fn for_workspace(
            &self,
            _workspace_root: &trogonai_harness_session::layout::WorkspaceRoot,
        ) -> trogonai_harness_session::DurableSessionPreferences {
            trogonai_harness_session::DurableSessionPreferences::new(ModelId::new("r-model").expect("a model name"))
        }
    }

    let sessions = MemoryPrivateDir::with_mode(trogonai_harness_host::Mode::PRIVATE_DIR);
    let root = trogonai_harness_session::root::SessionsRoot::over(
        trogonai_harness_host::private_state::PrivateStore::new(sessions),
        "/home/ada",
        trogonai_harness_session::log_markers::OpenMode::Writable,
    );
    let workspace_root =
        trogonai_harness_session::layout::WorkspaceRoot::new("/w").expect("an absolute workspace root");
    let store = trogonai_harness_session::store::SessionStore::new(root, workspace_root.clone(), Arc::new(NoMigration));
    let state = trogonai_harness_session::DurableSessionState::new(
        SessionId::new("s1").expect("a session id"),
        workspace_root,
        UnixMillis::new(100),
        trogonai_harness_session::DurableSessionPreferences::new(ModelId::new("r-model").expect("a model name")),
    );
    let wait = trogonai_harness_session::HeldCommitWait {
        within: Duration::from_secs(5),
        clock: Arc::clone(&ctx.clock),
        timer: Arc::clone(&ctx.timer),
        cancel: ctx.cancel.clone(),
    };

    let writable = futures_executor::block_on(trogonai_harness_session::start::start_writable_session(
        &store,
        state,
        &ctx.log_options,
        wait,
        &ctx.session_host(),
    ))
    .expect("a fresh in-memory session starts writable");
    *ctx.writable.lock().unwrap_or_else(std::sync::PoisonError::into_inner) =
        Some(NativeWritableSession::from_conversation(writable));
    ctx.remember_tool_session_id_from_writable();
}

fn a_call() -> ToolCall {
    ToolCall::local(
        ToolCallId::new("q-call").expect("a static call id"),
        ToolName::new("grep_files").expect("a static tool name"),
        "{}".to_owned(),
    )
}

fn approval_spec(call: &ToolCall) -> ToolSpec {
    ToolSpec {
        name: call.name.clone(),
        description: String::new(),
        input_schema: serde_json::json!({}),
        permission_target: trogonai_harness_contracts::PermissionTarget::ToolName,
        risk: trogonai_harness_contracts::ToolRisk::Reversible,
        permission_category: None,
    }
}

#[test]
fn admitted_call_gate_covers_only_the_same_call_tool_arguments_session_and_live_cancel() {
    with_ask_context(|ctx| {
        open_writable_session(ctx);
        let call = a_call();
        let mut parts = ctx.tool_machine(&call, &SessionGrants::new()).unwrap();
        parts.context.mode = trogonai_harness_contracts::PermissionMode::Ask;
        let session = parts.context.session_id.clone();
        let rules = ctx.tool_rule_gate(&SessionGrants::new());
        let rules = Arc::new(rules);
        let dispatcher = Dispatcher::new(trogonai_harness_tooling::Registry::new(), rules.clone())
            .admitting(&session.clone(), &call);
        let gate = dispatcher.gate();
        let mut spec = approval_spec(&call);
        let empty = serde_json::json!({});
        let allows = |spec: &ToolSpec, arguments: &serde_json::Value, context: &ToolContext| {
            matches!(
                futures_executor::block_on(gate.evaluate(spec, true, arguments, context)),
                PermissionDecision::Allow { .. }
            )
        };
        assert!(allows(&spec, &empty, &parts.context));
        assert!(!allows(&spec, &serde_json::json!({"changed":true}), &parts.context));
        parts.context.call_id = ToolCallId::new("other-call").unwrap();
        assert!(!allows(&spec, &empty, &parts.context));
        parts.context.call_id = call.id;
        parts.context.session_id = SessionId::new("other-session").unwrap();
        assert!(!allows(&spec, &empty, &parts.context));
        parts.context.session_id = session;
        spec.name = ToolName::new("other-tool").unwrap();
        assert!(!allows(&spec, &empty, &parts.context));
        spec.name = call.name;
        parts.context.cancel.cancel();
        assert!(!allows(&spec, &empty, &parts.context));
    });
}

#[test]
fn a_child_s_tools_are_rooted_at_its_own_workspace_and_not_the_run_s() {
    with_ask_context(|ctx| {
        open_writable_session(ctx);
        let parts = ctx.tool_machine(&a_call(), &SessionGrants::new()).unwrap();
        let run_roots = parts.context.workspace_roots.clone();
        let worktree = PathBuf::from("/agent/worktrees/repo-0011/child-1");

        let rooted = parts.for_child(worktree.clone(), ctx.deps.tool_registry.clone());

        assert_eq!(rooted.context.workspace_roots[0], worktree);
        assert_ne!(run_roots[0], worktree);
        assert_eq!(rooted.context.workspace_roots[1..], run_roots[1..]);
    });
}

#[test]
fn admitted_call_gate_preserves_explicit_policy_denial() {
    with_ask_context(|ctx| {
        open_writable_session(ctx);
        let call = a_call();
        let parts = ctx.tool_machine(&call, &SessionGrants::new()).unwrap();
        let rules = RuleGate::new(trogonai_harness_permissions::rule::PermissionRuleSet::new(vec![
            trogonai_harness_permissions::rule::PermissionRule::new(
                "*",
                "*",
                trogonai_harness_contracts::PermissionAction::Deny,
            ),
        ]));
        let rules = Arc::new(rules);
        let dispatcher = Dispatcher::new(trogonai_harness_tooling::Registry::new(), rules.clone())
            .admitting(&parts.context.session_id.clone(), &call);
        let gate = dispatcher.gate();
        assert!(matches!(
            futures_executor::block_on(gate.evaluate(
                &approval_spec(&call),
                true,
                &serde_json::json!({}),
                &parts.context,
            )),
            PermissionDecision::Deny {
                denial: DenialReason::PolicyDenied,
                ..
            }
        ));
    });
}

#[test]
fn admitted_run_command_keeps_the_execution_fingerprint_recheck() {
    let target = trogonai_harness_permissions::command_effect::TargetOs::Linux;
    let approved = CommandContext::new("printf approved", "/workspace", false, target);
    let authority = CommandExecutionAuthority::ShellAllowed {
        fingerprint: AdmissionFingerprint::new(&approved),
        source: ShellAuthorizationSource::InteractiveOnce,
    };
    let changed = CommandContext::new("printf changed", "/workspace", false, target);
    assert!(matches!(
        trogonai_harness_tooling::command_route::prepare_authorized_route(
            &trogonai_harness_host::Tracer::disabled(),
            &changed,
            &authority,
            target,
        ),
        Err(trogonai_harness_tooling::command_route::RouteError::CommandAuthorityContextMismatch)
    ));
}

/// Counterfactual: reverting `home: self.deps.tool_home.clone()` back to
/// `home: None` turns this red at the second assertion below --
/// `file_info` on `~/notes.txt` fails "Unable to resolve path:
/// ~/notes.txt (HomeNotSet)" even though `deps.tool_home` carries a real
/// path.
#[test]
fn a_tilde_path_argument_resolves_against_the_real_home_when_the_process_has_one() {
    with_ask_context(|ctx| {
        open_writable_session(ctx);
        ctx.deps.tool_home = Some(PathBuf::from("/home/ada"));
        ctx.deps.host = trogonai_harness_host::Host::builder(
            trogonai_harness_host::Capabilities::current(),
            Arc::new(FixedClock::new()) as Arc<dyn Clock>,
            Arc::new(trogonai_harness_host::memory::MemoryFileSystem::new().with_file("/home/ada/notes.txt", "hi"))
                as Arc<dyn trogonai_harness_host::fs::FileSystem>,
            Arc::new(OfflineTransport) as Arc<dyn trogonai_harness_host::HttpTransport>,
            Arc::new(trogonai_harness_host::NoSecretStore) as Arc<dyn trogonai_harness_host::secrets::SecretStore>,
            Arc::new(trogonai_harness_host::NoUrlOpener) as Arc<dyn trogonai_harness_host::secrets::UrlOpener>,
        )
        .build();

        let parts = ctx
            .tool_machine(&a_call(), &SessionGrants::new())
            .expect("the session opened above carries a known id");
        assert_eq!(
            parts.context().home.as_deref(),
            Some(std::path::Path::new("/home/ada")),
            "tool_machine must read the real home off RunDeps.tool_home, not hardcode None"
        );

        let outcome = futures_executor::block_on(
            trogonai_harness_tools::FileInfoTool::default()
                .call(serde_json::json!({ "path": "~/notes.txt" }), parts.context()),
        )
        .expect("a `~` path resolves against the real home rather than being refused");
        assert!(
            outcome.content.contains("notes.txt"),
            "file_info should report on the resolved file: {}",
            outcome.content
        );
    });
}

/// This is what makes the positive case mean something: without this half, a bug that resolved every `~` path against some made-up directory regardless of `tool_home` would also pass the test above.
#[test]
#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    expect(
        error_string_comparison,
        reason = "the refusal must name `HomeNotSet`, and the tool error carries that name only in its message"
    )
)]
fn a_tilde_path_argument_is_refused_when_the_process_has_no_home() {
    with_ask_context(|ctx| {
        open_writable_session(ctx);
        // `test_prompt_run_deps_with_process` already defaults
        // `tool_home: None`; asserted here so this negative case does
        // not depend on that default silently changing underneath it.
        assert!(ctx.deps.tool_home.is_none());

        let parts = ctx
            .tool_machine(&a_call(), &SessionGrants::new())
            .expect("the session opened above carries a known id");
        assert!(parts.context().home.is_none());

        let outcome = futures_executor::block_on(
            trogonai_harness_tools::FileInfoTool::default()
                .call(serde_json::json!({ "path": "~/notes.txt" }), parts.context()),
        );
        let error = outcome.expect_err("no HOME means a `~` path must be refused, not guessed at");
        let message = error.to_string();
        assert!(
            message.contains("HomeNotSet"),
            "the refusal should name HomeNotSet: {message}"
        );
    });
}

/// Counterfactual: before this row's fix, `tool_machine` hardcoded
/// `tool_result_store: None` on every call, so `ReadToolResultTool`
/// answered NO_STORE for every headless `ask` tool call no matter what a
/// session had stored. Reverting `tool_result_store: self.tool_result_store()`
/// to `tool_result_store: None` turns this red at the second assertion
/// below: `a turn with an open, capability-bearing session returns a
/// store` fails, the same panic message the trogonai-harness-acp twin of this test
/// produces under the same sabotage.
///
/// The negative control here is not "no session at all" -- with no
/// session id known yet, `tool_machine` returns `None` outright (its own
/// documented contract), so there is no `context()` to inspect. Instead
/// this takes `writable` back out after opening it, the same gap
/// `AskContext::tool_machine`'s own doc comment names: "`writable` is
/// also temporarily `None` while `AskContext::with_writable_session`
/// awaits session I/O." The cached `tool_session_id` survives that gap
/// and `tool_machine` still returns `Some`, so this reaches the same
/// `tool_result_store` branch the positive case does rather than
/// short-circuiting before it -- a permanently-`None` accessor cannot
/// pass this either.
#[test]
fn a_stored_tool_result_this_runs_own_session_wrote_reads_back_through_read_tool_result() {
    with_ask_context(|ctx| {
        open_writable_session(ctx);

        let taken = ctx
            .writable
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        assert!(
            ctx.tool_machine(&a_call(), &SessionGrants::new())
                .expect("the session id stays cached across the gap")
                .context()
                .tool_result_store
                .is_none(),
            "a turn whose writable session is momentarily taken out must not claim a store"
        );
        *ctx.writable.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = taken;

        let stored_text = "needle-in-a-stored-result ".repeat(64);
        let handle = {
            let mut writable_guard = ctx.writable.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            let writable = writable_guard.as_mut().expect("the session just restored is open");
            let capability = writable
                .child_capability()
                .expect("a freshly started session carries an installed child capability");
            futures_executor::block_on(trogonai_harness_tools::result_store::store_large_result(
                capability,
                "q-call",
                "grep_files",
                &stored_text,
            ))
            .expect("the in-memory session store accepts the write")
        };

        let parts = ctx
            .tool_machine(&a_call(), &SessionGrants::new())
            .expect("the session opened above carries a known id");
        assert!(
            parts.context().tool_result_store.is_some(),
            "a turn with an open, capability-bearing session returns a store"
        );

        let outcome = futures_executor::block_on(
            trogonai_harness_tools::ReadToolResultTool::default()
                .call(serde_json::json!({ "handle": handle.as_str() }), parts.context()),
        )
        .expect("the stored result is read back, not refused as absent");

        assert!(
            outcome.content.contains("needle-in-a-stored-result"),
            "the window read back should contain what was actually stored: {}",
            outcome.content
        );
    });
}

/// Row 1563: before this fix, [`ToolMachineParts::machine`] hardcoded
/// `journal: None` on every call this run made, so a native interactive
/// session's own top-level tool dispatch was the only path that ever
/// wrote into `/trace`'s Tool Calls section (`entry/mod.rs`'s
/// `journal: Some(journal)` off `self.diagnostics`, `entry/mod.rs:8871`).
/// A queued-prompt turn run through `ask::run` -- and a subagent child's
/// turn through [`crate::ask::subagent_child::AskChild::run`], which
/// shares this exact `tool_machine()` call and reads the same
/// `AskContext::journal` -- left no trace at all.
///
/// Modeled on `entry::mod::tests::a_real_resize_names_itself_in_the_rendered_trace_report_not_just_the_recorded_ring`:
/// this drives a real tool call through [`AskContext::tool_machine`] and
/// `trogonai_harness_agent::tool_runtime::execute_tool_call`, the same production call
/// a live turn makes, and asserts on `build_trace_report`'s own rendered
/// text -- not on the journal's `tool_calls()` ring directly -- with
/// everything outside the `## Tool Calls` section diffed byte for byte
/// between a pre-call and a post-call render.
///
/// Counterfactual: reverting `journal: self.journal.as_deref()`
/// (`ToolMachineParts::machine`, above) back to `journal: None` turns
/// this red at the final assertion: `after_section` falls back to the
/// same `(none recorded)` placeholder `before_section` already carries,
/// because nothing was ever handed a journal to record into.
#[test]
fn a_native_turns_tool_call_names_itself_in_the_rendered_trace_report_not_just_the_recorded_journal() {
    with_ask_context(|ctx| {
        open_writable_session(ctx);

        let journal = trogonai_harness_agent::compaction_trace::SessionTraceJournal::new(
            trogonai_harness_agent::diagnostics::SessionDiagnostics::new(),
        );
        ctx.journal = Some(Arc::clone(&journal) as Arc<dyn ToolCallJournal>);

        let render_report = || -> String {
            let diagnostics = journal.lock();
            trogonai_harness_composition::trace_report::build_trace_report(
                std::time::UNIX_EPOCH,
                &trogonai_harness_composition::trace_report::Summary {
                    version: "test",
                    revision: "",
                    platform: "test",
                    build: "test",
                    model: "rust-model",
                    fast_mode: false,
                    permission_mode: "ask",
                    sandbox: "none",
                    workspace: "test-workspace",
                },
                &diagnostics,
                trogonai_harness_composition::trace_report::Sections::default(),
            )
        };

        let before = render_report();
        assert!(
            !before.contains("name=grep_files"),
            "a fresh session must not already show this call anywhere in its /trace \
                 report: {before}"
        );

        let call = a_call();
        let parts = ctx
            .tool_machine(&call, &SessionGrants::new())
            .expect("the session opened above carries a known id");
        let machine = parts.machine(ctx.clock.as_ref());
        let _ = futures_executor::block_on(trogonai_harness_agent::tool_runtime::execute_tool_call(
            &machine,
            &[],
            &SessionGrants::new(),
            call,
            1_000_000,
        ));

        let after = render_report();

        // Split each report at the `## Tool Calls` section so the prefix
        // and suffix around it can be compared byte for byte. Anything
        // but that section changing between the two renders would mean
        // this call leaked into some other section's evidence.
        fn split(report: &str) -> (&str, &str, &str) {
            const HEADER: &str = "## Tool Calls";
            const NEXT_HEADER: &str = "## Subagents";
            let header_at = report
                .find(HEADER)
                .expect("build_trace_report always writes the Tool Calls header");
            let next_at = report[header_at..]
                .find(NEXT_HEADER)
                .map(|offset| header_at + offset)
                .expect("Subagents always follows Tool Calls");
            (&report[..header_at], &report[header_at..next_at], &report[next_at..])
        }
        let (before_prefix, before_section, before_suffix) = split(&before);
        let (after_prefix, after_section, after_suffix) = split(&after);

        assert_eq!(
            before_prefix, after_prefix,
            "driving a tool call must not change anything before the Tool Calls section"
        );
        assert_eq!(
            before_suffix, after_suffix,
            "driving a tool call must not change anything after the Tool Calls section"
        );
        assert!(
            before_section.contains("(none recorded)"),
            "the pre-call report's own Tool Calls section must be the empty placeholder: \
                 {before_section}"
        );
        assert!(
            after_section.contains("last=1") && after_section.contains("name=grep_files"),
            "the rendered /trace report must name the call just driven through the real \
                 production path (`AskContext::tool_machine` -> its journal ->\
                 `build_trace_report`), not just an empty Tool Calls section: {after_section}"
        );
    });
}

#[test]
fn the_machine_runs_in_the_source_the_runs_turn_was_numbered_with() {
    with_ask_context(|ctx| {
        open_writable_session(ctx);

        // No admitted worker turn and no recovery checkpoint: the tracer's counter numbers it.
        ctx.turn_source = run::turn_of_ask(None, None, &ctx.tracer).unwrap().source();
        let parts = ctx.tool_machine(&a_call(), &SessionGrants::new()).unwrap();
        assert_eq!(
            parts.machine(ctx.clock.as_ref()).turn_source,
            trogonai_harness_types::TurnSource::Process
        );

        // A recovery checkpoint's rerun keeps its turn, so its key must not name this run.
        ctx.turn_source = run::turn_of_ask(None, Some(trogonai_harness_types::TurnId::new(4)), &ctx.tracer)
            .unwrap()
            .source();
        let parts = ctx.tool_machine(&a_call(), &SessionGrants::new()).unwrap();
        assert_eq!(
            parts.machine(ctx.clock.as_ref()).turn_source,
            trogonai_harness_types::TurnSource::Durable
        );
    });
}
