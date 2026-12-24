//! Unit tests for the `ask::tool_permission` module.

use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::rc::Rc;
use std::sync::Arc;

use trogonai_harness_contracts::ToolContext;
use trogonai_harness_contracts::permission::PermissionAction;
use trogonai_harness_host::memory::{MemoryFileSystem, OfflineTransport, memory_host};
use trogonai_harness_host::trace::Tracer;
use trogonai_harness_permissions::classification::ReviewOrigin;
use trogonai_harness_permissions::command_effect::TargetOs;
use trogonai_harness_permissions::grant::SessionGrants;
use trogonai_harness_permissions::rule::PermissionRuleSet;
use trogonai_harness_permissions::session_state::SessionPermissions;
use trogonai_harness_permissions::target::WorkspaceTargets;
use trogonai_harness_tooling::command_admission::ToolExecutionAuthority;
use trogonai_harness_tooling::run_command::CommandHost;
use trogonai_harness_tooling::{AutomaticReview, HostSandboxDefault, NoDynamicTools};
use trogonai_harness_types::{Message, ModelId, SessionId, ToolCallId, ToolName};
use trogonai_harness_workspace::{AccessScope, PathResolver, WorkspaceRoot};

use super::*;
use crate::ask::run::{self, OutputMode};
use crate::ask::test_fixtures::{TestAskConfigDeps, test_prompt_run_deps_with_process};

fn name(raw: &str) -> ToolName {
    ToolName::new(raw).expect("a static tool name")
}

/// A dynamic tool catalog advertising exactly the names it is built
/// with. Mirrors `trogonai_harness_acp::prompt::tool_permission`'s own test fixture of
/// the same shape.
struct Advertised(&'static [&'static str]);

#[async_trait::async_trait(?Send)]
impl trogonai_harness_tooling::DynamicToolCatalog for Advertised {
    async fn is_available(&self, name: &ToolName) -> bool {
        self.0.contains(&name.as_str())
    }
}

fn a_call(raw: &str) -> ToolCall {
    ToolCall::local(
        ToolCallId::new("c1").expect("a static call id"),
        name(raw),
        "{}".to_owned(),
    )
}

struct TestReviewTurn {
    tool_calls: [ToolCall; 1],
    root_message: String,
}

impl TestReviewTurn {
    fn init(root_text: &str, call: ToolCall) -> Self {
        Self {
            tool_calls: [call],
            root_message: root_text.to_owned(),
        }
    }

    fn context<'a>(&'a self, model: &'a ModelId, pending_assistant: &'a Message) -> ReviewTurnContext<'a> {
        ReviewTurnContext {
            model,
            pending_assistant,
            target_call_id: &self.tool_calls[0].id,
            origin: ReviewOrigin::Root,
            review_attempt_available: true,
            trusted_root_context: &self.root_message,
            current_turn_untrusted_messages: &[],
            current_root_request: &self.root_message,
            calls: trogonai_harness_permissions::review_calls::ReviewCalls::unrecorded(),
        }
    }
}

#[test]
fn a_test_review_turn_carries_the_one_call_it_was_built_with() {
    let turn = TestReviewTurn::init("do it", a_call("fs_read"));
    let model = ModelId::new("openai/gpt-5").expect("a static model id");
    let assistant = Message::assistant(None, vec![a_call("fs_read")]);

    let context = turn.context(&model, &assistant);

    assert_eq!(context.target_call_id, &a_call("fs_read").id);
    assert_eq!(context.origin, ReviewOrigin::Root);
    assert_eq!(context.current_root_request, "do it");
}

/// Everything one call's admission is read against, minus the borrows a
/// test has to hold itself. Mirrors `trogonai_harness_acp::prompt::tool_permission`'s
/// own test fixture of the same shape.
struct Bench {
    context: ToolContext,
    registry: trogonai_harness_tooling::Registry,
    targets: WorkspaceTargets,
    resolver: PathResolver,
    root: WorkspaceRoot,
    scope: AccessScope,
    tracer: Tracer,
    rules: PermissionRuleSet,
    grants: SessionGrants,
    state: Option<Arc<SessionPermissions>>,
}

impl Bench {
    pub fn new() -> Self {
        Self::over(MemoryFileSystem::new().with_directory("/w"))
    }

    /// The same bench over a workspace with something already in it, for
    /// a test whose call names files that have to resolve.
    pub fn over(workspace: MemoryFileSystem) -> Self {
        let files = Arc::new(workspace.clone());
        Self {
            context: ToolContext {
                cancel: trogonai_harness_host::cancel::CancelToken::new(),
                trace_parent: None,
                host: memory_host(workspace),
                session_id: SessionId::new("ask").expect("a static session id"),
                call_id: ToolCallId::new("c1").expect("a static call id"),
                mode: trogonai_harness_contracts::permission::PermissionMode::Auto,
                workspace_roots: vec![std::path::PathBuf::from("/w")],
                home: None,
                tool_result_store: None,
            },
            registry: trogonai_harness_tooling::Registry::new(),
            targets: WorkspaceTargets::new(PathResolver::new(Arc::clone(&files) as Arc<_>)),
            resolver: PathResolver::new(Arc::clone(&files) as Arc<_>),
            root: WorkspaceRoot::new("/w").expect("an absolute root"),
            scope: AccessScope::primary_only(WorkspaceRoot::new("/w").expect("an absolute root")),
            tracer: Tracer::disabled(),
            rules: PermissionRuleSet::new(Vec::new()),
            grants: SessionGrants::new(),
            state: Some(Arc::new(SessionPermissions::new())),
        }
    }

    /// The same bench reading its calls against `rules` instead of the empty set.
    fn judging_against(mut self, rules: PermissionRuleSet) -> Self {
        self.rules = rules;
        self
    }

    /// The resolved admission, built and handed to `body` while
    /// everything it borrows is still alive. The four `request_*`
    /// wrappers this module ports take this type directly, rather than
    /// the fused [`AcpAdmission`] `with_admission` hands the ACP tests.
    fn with_resolved_admission<Body, Out>(&self, mode: PermissionMode, body: Body) -> Out
    where
        Body: FnOnce(ResolvedAdmission<'_>) -> Out,
    {
        let command = CommandHost {
            workspace_root: &self.root,
            resolver: &self.resolver,
            target_os: TargetOs::MacOs,
            login_shell: Some(Path::new("/bin/zsh")),
        };
        let judgement = CallJudgement {
            registry: &self.registry,
            targets: &self.targets,
            context: &self.context,
            command: &command,
            dynamic: &NoDynamicTools,
        };
        let review = AutomaticReview {
            reviewer: None,
            tracer: &self.tracer,
        };
        let base = ResolvedAdmission {
            judgement: &judgement,
            rules: &self.rules,
            scope: &self.scope,
            grants: &self.grants,
            state: self.state.as_deref(),
            answered_now: None,
            review: &review,
            sandbox_default: HostSandboxDefault::None,
            mode,
        };
        body(base)
    }

    /// The admission, built and handed to `body` while everything it
    /// borrows is still alive.
    fn with_admission<Body, Out>(&self, mode: PermissionMode, body: Body) -> Out
    where
        Body: FnOnce(&AcpAdmission<'_>) -> Out,
    {
        self.with_resolved_admission(mode, |base| body(&cli_admission_context(base, None)))
    }
}

async fn unreachable_process_queued_prompt() -> Result<(), run::ProcessQueuedPromptError> {
    unreachable!("with_ask_context leaves process_queued_prompt unexercised")
}

/// An [`AskContext`] built from [`TestAskConfigDeps`] and
/// [`test_prompt_run_deps_with_process`], with `process_queued_prompt` a
/// stub none of these tests call, since none of them exercise a prompt
/// turn.
fn with_ask_context<Body, Out>(output_mode: OutputMode, body: Body) -> Out
where
    Body: FnOnce(&AskContext<'_, OfflineTransport>) -> Out,
{
    let config_deps = TestAskConfigDeps::new();
    let credential_resolver = config_deps.credential_resolver();
    let cfg = config_deps.config(&credential_resolver);
    let process: run::ProcessQueuedPromptFn<OfflineTransport> =
        Rc::new(|_ctx, _sink, _lifecycle, _runtime_config, _prompt| {
            Box::pin(unreachable_process_queued_prompt())
                as Pin<Box<dyn std::future::Future<Output = Result<(), run::ProcessQueuedPromptError>>>>
        });
    let deps = test_prompt_run_deps_with_process(process);
    let mut ctx = AskContext::new(cfg, deps, PathBuf::from("/w"));
    ctx.output_mode = output_mode;
    body(&ctx)
}

#[test]
fn a_default_safe_search_is_admitted_with_or_without_a_rule_allowing_it() {
    let call = a_call("web_search");
    let arguments = serde_json::json!({"query": "current news"});

    with_ask_context(OutputMode::Raw, |ctx| {
        for bench in [
            Bench::new(),
            Bench::new().judging_against(crate::ask::test_fixtures::test_permission_rule_set(
                "web_search",
                "*",
                PermissionAction::Allow,
            )),
        ] {
            let outcome = bench.with_resolved_admission(PermissionMode::Auto, |base| {
                futures_executor::block_on(request_tool_permission_outcome(
                    ctx,
                    base,
                    &call,
                    &arguments,
                    PermissionMode::Auto,
                ))
            });

            assert!(matches!(
                outcome,
                Ok(PermissionOutcome::Admitted {
                    authority: ToolExecutionAuthority::Ordinary,
                    ..
                })
            ));
        }
    });
}

#[test]
fn a_call_nothing_admits_is_refused_down_the_ordinary_ladder() {
    let bench = Bench::new();
    let outcome = bench.with_admission(PermissionMode::Ask, |admission| {
        futures_executor::block_on(admission.tool_permission(
            &a_call("fs_read"),
            &serde_json::json!({"path": "/w/f.txt"}),
            None,
            None,
        ))
    });

    assert!(outcome.is_ok());
}

#[test]
fn the_plain_target_is_what_permission_target_for_call_answers() {
    let bench = Bench::new();
    let command = CommandHost {
        workspace_root: &bench.root,
        resolver: &bench.resolver,
        target_os: TargetOs::MacOs,
        login_shell: Some(Path::new("/bin/zsh")),
    };
    let advertised = Advertised(&["fs_read"]);
    let judgement = CallJudgement {
        registry: &bench.registry,
        targets: &bench.targets,
        context: &bench.context,
        command: &command,
        dynamic: &advertised,
    };

    let target = futures_executor::block_on(permission_target_for_call(
        &judgement,
        &name("fs_read"),
        &serde_json::json!({"path": "/w/f.txt"}),
    ))
    .expect("a registered tool with a path argument");

    assert_eq!(target, "fs_read");
}

#[test]
fn a_configured_rule_points_at_a_narrower_permission_rule() {
    let (headline, reason, hint) = blocked_action_guidance(PermissionRequirement::ConfiguredRule, PermissionMode::Ask);

    assert_eq!(headline, "trogonai-agent ask: permission required by configured rule");
    assert_eq!(reason, "noninteractive_permission_prompt_unavailable");
    assert!(hint.contains("narrow matching permission rule"));
}

#[test]
fn approval_required_under_auto_points_at_the_interactive_shell() {
    let (headline, _reason, hint) =
        blocked_action_guidance(PermissionRequirement::ApprovalRequired, PermissionMode::Auto);

    assert_eq!(
        headline,
        "trogonai-agent ask: permission required for tool execution in noninteractive mode"
    );
    assert!(hint.contains("human approval is required"));
}

#[test]
fn approval_required_outside_auto_points_at_rerunning_with_auto() {
    let (headline, _reason, hint) =
        blocked_action_guidance(PermissionRequirement::ApprovalRequired, PermissionMode::Ask);

    assert_eq!(
        headline,
        "trogonai-agent ask: permission required for tool execution in noninteractive mode"
    );
    assert!(hint.contains("rerun with --auto"));
}

#[test]
fn finish_cli_permission_outcome_passes_a_non_permission_required_refusal_through() {
    with_ask_context(OutputMode::Json, |ctx| {
        let outcome = finish_cli_permission_outcome(
            ctx,
            &a_call("fs_read"),
            PermissionMode::Ask,
            PermissionOutcome::refused(DenialReason::UserDenied),
        );

        assert!(matches!(
            outcome,
            Ok(PermissionOutcome::Refused {
                denial: DenialReason::UserDenied,
                ..
            })
        ));
        assert_eq!(ctx.tool_call_records.borrow().len(), 0);
    });
}

#[test]
fn finish_cli_permission_outcome_records_a_rejection_and_errors_under_json_output() {
    with_ask_context(OutputMode::Json, |ctx| {
        let outcome = finish_cli_permission_outcome(
            ctx,
            &a_call("fs_read"),
            PermissionMode::Ask,
            PermissionOutcome::Refused {
                denial: DenialReason::PermissionRequired,
                rule: None,
                requirement: None,
                tool_failure: None,
                feedback: None,
                auto_review: None,
            },
        );

        assert!(matches!(outcome, Err(NonInteractivePermissionRequiredError)));
        assert_eq!(ctx.tool_call_records.borrow().len(), 1);
    });
}

#[test]
fn finish_cli_permission_outcome_errors_without_recording_outside_json_output() {
    with_ask_context(OutputMode::Raw, |ctx| {
        let outcome = finish_cli_permission_outcome(
            ctx,
            &a_call("fs_read"),
            PermissionMode::Ask,
            PermissionOutcome::Refused {
                denial: DenialReason::PermissionRequired,
                rule: None,
                requirement: Some(PermissionRequirement::ConfiguredRule),
                tool_failure: None,
                feedback: None,
                auto_review: None,
            },
        );

        assert!(matches!(outcome, Err(NonInteractivePermissionRequiredError)));
        assert_eq!(ctx.tool_call_records.borrow().len(), 0);
    });
}

#[test]
fn record_tool_call_rejected_appends_an_error_record_under_json_output() {
    with_ask_context(OutputMode::Json, |ctx| {
        record_tool_call_rejected(ctx, &a_call("fs_write"), "Permission required", None);

        let records = ctx.tool_call_records.borrow();
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].name, "fs_write");
        assert_eq!(records[0].status, "error");
        assert_eq!(records[0].command_result_json, None);
    });
}

#[test]
fn record_tool_call_rejected_carries_the_given_command_result_json() {
    with_ask_context(OutputMode::Json, |ctx| {
        record_tool_call_rejected(
            ctx,
            &a_call("run_command"),
            "Permission required",
            Some("{\"exit_code\":1}".to_owned()),
        );

        let records = ctx.tool_call_records.borrow();
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].command_result_json.as_deref(), Some("{\"exit_code\":1}"));
    });
}

#[test]
fn record_tool_call_rejected_writes_nothing_outside_json_output() {
    with_ask_context(OutputMode::Raw, |ctx| {
        record_tool_call_rejected(ctx, &a_call("fs_write"), "Permission required", None);

        assert_eq!(ctx.tool_call_records.borrow().len(), 0);
    });
}

#[test]
fn request_tool_permission_outcome_admits_a_call_nothing_classifies() {
    let bench = Bench::new();

    with_ask_context(OutputMode::Raw, |ctx| {
        let outcome = bench.with_resolved_admission(PermissionMode::Ask, |base| {
            futures_executor::block_on(request_tool_permission_outcome(
                ctx,
                base,
                &a_call("fs_read"),
                &serde_json::json!({"path": "/w/f.txt"}),
                PermissionMode::Ask,
            ))
        });

        assert!(matches!(outcome, Ok(PermissionOutcome::Admitted { .. })));
    });
}

#[test]
fn request_tool_permission_outcome_with_request_admits_a_call_nothing_classifies() {
    let bench = Bench::new();

    with_ask_context(OutputMode::Raw, |ctx| {
        let outcome = bench.with_resolved_admission(PermissionMode::Ask, |base| {
            futures_executor::block_on(request_tool_permission_outcome_with_request(
                ctx,
                base,
                None,
                &a_call("fs_read"),
                &serde_json::json!({"path": "/w/f.txt"}),
                None,
                None,
                PermissionMode::Ask,
            ))
        });

        assert!(matches!(outcome, Ok(PermissionOutcome::Admitted { .. })));
    });
}

#[test]
fn request_prepared_file_mutation_permission_outcome_for_runtime_passes_a_denied_preflight_through() {
    let bench = Bench::new();

    with_ask_context(OutputMode::Raw, |ctx| {
        let outcome = bench.with_resolved_admission(PermissionMode::Auto, |base| {
            futures_executor::block_on(request_prepared_file_mutation_permission_outcome_for_runtime(
                ctx,
                base,
                None,
                FileMutationPreflight::Denied(None),
                &a_call("fs_write"),
                None,
                PermissionMode::Auto,
            ))
        });

        assert!(matches!(
            outcome,
            Ok(PermissionOutcome::Refused {
                denial: DenialReason::PolicyDenied,
                ..
            })
        ));
    });
}

#[test]
fn permission_outcome_failure_writer_preserves_exact_error_type_and_identity() {
    let failure = fail_permission_outcome(NonInteractivePermissionRequiredError);
    assert!(matches!(
        failure,
        Err(CliPermissionError::NonInteractive(
            NonInteractivePermissionRequiredError
        ))
    ));
}
