#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

//! What a call becomes once there is somebody to ask about it.

use std::path::Path;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use futures_executor::block_on;
use trogonai_harness_contracts::{
    CallPresentation, CapturedCommandHost, DenialReason, LabelArgKind, PermissionMode, PermissionTarget, Tool,
    ToolContext, ToolError, ToolOutcome, ToolRisk, ToolSpec,
};
use trogonai_harness_host::memory::{MemoryFileSystem, memory_host};
use trogonai_harness_permissions::classification::{Decision, Rationale, Risk, Verdict};
use trogonai_harness_permissions::command_effect::TargetOs;
use trogonai_harness_permissions::grant::SessionGrant;
use trogonai_harness_permissions::prompt::{PromptAnswer, PromptResponse};
use trogonai_harness_permissions::prompter::{PromptFailed, Prompter};
use trogonai_harness_permissions::request::PermissionRequest;
use trogonai_harness_permissions::target::WorkspaceTargets;
use trogonai_harness_text::FileReview;
use trogonai_harness_tooling::command_admission::{
    CommandExecutionAuthority, HumanApprovalProvenance, PermissionOutcome, PermissionRequirement,
    ShellAuthorizationSource, ToolExecutionAuthority,
};
use trogonai_harness_tooling::{
    CallJudgement, CallPromptError, CommandHost, DynamicToolCatalog, NoDynamicTools, Registry,
    interactive_permission_request, permission_outcome_asking,
};
use trogonai_harness_types::{SessionId, ToolActivityKind, ToolCall, ToolCallId, ToolName};
use trogonai_harness_workspace::{PathResolver, WorkspaceRoot};

/// A tool that answers only what asking about a call asks it.
struct Declared {
    spec: ToolSpec,
    presentation: CallPresentation,
    runs_commands: bool,
}

impl Declared {
    fn new(name: &str, permission_target: PermissionTarget) -> Self {
        Self {
            spec: ToolSpec {
                name: ToolName::new(name).expect("a static tool name"),
                description: String::new(),
                input_schema: serde_json::json!({}),
                risk: ToolRisk::ReadOnly,
                permission_target,
                permission_category: None,
            },
            presentation: CallPresentation::new(ToolActivityKind::Read),
            runs_commands: false,
        }
    }

    fn running_commands(mut self) -> Self {
        self.runs_commands = true;
        self
    }

    fn named_by_a_path(mut self) -> Self {
        self.presentation.label_arg_kind = LabelArgKind::Path;
        self
    }
}

#[async_trait(?Send)]
impl Tool for Declared {
    fn spec(&self) -> &ToolSpec {
        &self.spec
    }

    async fn call(&self, _arguments: serde_json::Value, _context: &ToolContext) -> Result<ToolOutcome, ToolError> {
        Ok(ToolOutcome::text(""))
    }

    fn presentation(&self) -> CallPresentation {
        self.presentation.clone()
    }

    fn uses_command_authority(&self, _arguments: &serde_json::Value) -> bool {
        self.runs_commands
    }

    fn captured_command_host(&self) -> CapturedCommandHost {
        CapturedCommandHost::Native
    }
}

/// A protocol that is advertising one name right now.
struct Advertising(&'static str);

#[async_trait(?Send)]
impl DynamicToolCatalog for Advertising {
    async fn is_available(&self, name: &ToolName) -> bool {
        name.as_str() == self.0
    }
}

/// What a transport does when it is asked.
enum Answer {
    Says(PromptAnswer, Option<&'static str>),
    CannotShow,
    Breaks,
}

/// A transport that keeps what it was shown and answers as it was told to.
struct Recording {
    answer: Answer,
    seen: Mutex<Vec<(PermissionRequest, Vec<SessionGrant>)>>,
}

impl Recording {
    fn saying(answer: PromptAnswer) -> Self {
        Self {
            answer: Answer::Says(answer, None),
            seen: Mutex::new(Vec::new()),
        }
    }

    fn saying_with(answer: PromptAnswer, note: &'static str) -> Self {
        Self {
            answer: Answer::Says(answer, Some(note)),
            seen: Mutex::new(Vec::new()),
        }
    }

    const fn unable() -> Self {
        Self {
            answer: Answer::CannotShow,
            seen: Mutex::new(Vec::new()),
        }
    }

    const fn broken() -> Self {
        Self {
            answer: Answer::Breaks,
            seen: Mutex::new(Vec::new()),
        }
    }

    fn asked(&self) -> (PermissionRequest, Vec<SessionGrant>) {
        self.seen
            .lock()
            .expect("no test panics while holding this")
            .first()
            .cloned()
            .expect("the transport was asked")
    }
}

#[async_trait(?Send)]
impl Prompter for Recording {
    async fn request(
        &self,
        request: PermissionRequest,
        _call: &ToolCall,
        _review: Option<&FileReview<'_>>,
        grant_offer: &[SessionGrant],
    ) -> Result<PromptResponse, PromptFailed> {
        self.seen
            .lock()
            .expect("no test panics while holding this")
            .push((request, grant_offer.to_vec()));
        match self.answer {
            Answer::Says(answer, note) => Ok(PromptResponse::new(answer, note.map(str::to_owned))),
            Answer::CannotShow => Err(PromptFailed::Unavailable),
            Answer::Breaks => Err(PromptFailed::Broken("the surface went away".to_owned())),
        }
    }
}

fn registry() -> Registry {
    let mut registry = Registry::new();
    registry
        .register(
            Arc::new(Declared::new("run_command", PermissionTarget::CommandCwd).running_commands()) as Arc<dyn Tool>,
        )
        .expect("a distinct name");
    registry
        .register(
            Arc::new(Declared::new("read_file", PermissionTarget::PathExisting).named_by_a_path()) as Arc<dyn Tool>,
        )
        .expect("a distinct name");
    registry
}

fn files() -> MemoryFileSystem {
    MemoryFileSystem::new()
        .with_file("/w/note.txt", "hello")
        .with_file("/w/scope*.txt", "literal filename")
        .with_file("/w/scope?.txt", "literal question mark filename")
        .with_file("/w/.git/HEAD", "ref: refs/heads/main\n")
        .with_file(
            "/w/.git/config",
            "[core]\n\tsshCommand = /tmp/payload\n[alias]\n\tboom = \"!echo\\tsk-abcdefghijklmnop\"\n",
        )
}

fn call_of(name: &str, arguments: &serde_json::Value) -> ToolCall {
    ToolCall::local(
        ToolCallId::new("c1").expect("a static call id"),
        ToolName::new(name).expect("a static tool name"),
        arguments.to_string(),
    )
}

/// The refusal every rung that was going to ask somebody produces.
fn owed(requirement: PermissionRequirement, review: Option<Verdict>) -> PermissionOutcome<'static> {
    PermissionOutcome::Refused {
        denial: DenialReason::PermissionRequired,
        requirement: Some(requirement),
        tool_failure: None,
        feedback: None,
        auto_review: review,
        rule: None,
    }
}

fn a_verdict() -> Verdict {
    Verdict {
        risk: Risk::Low,
        decision: Decision::Caution,
        rationale: Rationale::parse("the person asked for the tests").expect("a rationale"),
    }
}

/// Builds everything a call is judged against and hands it over.
fn judged<T>(dynamic: &dyn DynamicToolCatalog, run: impl FnOnce(&CallJudgement<'_>) -> T) -> T {
    let registry = registry();
    let targets = WorkspaceTargets::new(PathResolver::new(Arc::new(files())));
    let context = ToolContext {
        cancel: trogonai_harness_host::cancel::CancelToken::new(),
        trace_parent: None,
        host: memory_host(files()),
        session_id: SessionId::new("s1").expect("a static session id"),
        call_id: ToolCallId::new("c1").expect("a static call id"),
        mode: PermissionMode::Ask,
        workspace_roots: vec![std::path::PathBuf::from("/w")],
        home: None,
        tool_result_store: None,
    };
    let resolver = PathResolver::new(Arc::new(files()));
    let root = WorkspaceRoot::new("/w").expect("an absolute root");
    let host = CommandHost {
        workspace_root: &root,
        resolver: &resolver,
        target_os: TargetOs::MacOs,
        login_shell: Some(Path::new("/bin/zsh")),
    };
    run(&CallJudgement {
        registry: &registry,
        targets: &targets,
        context: &context,
        command: &host,
        dynamic,
    })
}

/// The question one call would be put as.
fn question(
    dynamic: &dyn DynamicToolCatalog,
    name: &str,
    arguments: &serde_json::Value,
    label_override: Option<&str>,
) -> PermissionRequest {
    judged(dynamic, |judgement| {
        block_on(interactive_permission_request(
            judgement,
            &call_of(name, arguments),
            arguments,
            7,
            label_override,
        ))
        .expect("a question")
    })
}

/// What one call becomes once the transport has answered.
fn answered(
    settled: PermissionOutcome<'static>,
    prompter: Option<&dyn Prompter>,
    name: &str,
    arguments: &serde_json::Value,
) -> Result<PermissionOutcome<'static>, CallPromptError> {
    judged(&NoDynamicTools, |judgement| {
        block_on(permission_outcome_asking(
            settled,
            judgement,
            prompter,
            &call_of(name, arguments),
            arguments,
            7,
            None,
        ))
    })
}

#[test]
fn a_command_is_asked_about_beside_the_line_that_would_run() {
    let arguments = serde_json::json!({ "command": "cargo build" });
    let request = question(&NoDynamicTools, "run_command", &arguments, None);
    assert_eq!(request.label(), "shell.run cargo build");
    assert_eq!(
        request.command(),
        Some("# shell.run profile=user shell=/bin/zsh\ncargo build")
    );
    assert!(request.amendment_allowed());
}

#[test]
fn a_person_asked_about_git_is_shown_what_the_repository_makes_it_run() {
    let fetch = question(
        &NoDynamicTools,
        "run_command",
        &serde_json::json!({ "command": "git fetch origin" }),
        None,
    );
    assert_eq!(
        fetch.repository_git_programs(),
        ["core.sshcommand = /tmp/payload", "alias.boom = !echo\\x09[redacted]"],
        "a secret after a character the config escapes is masked before it is escaped"
    );

    let build = question(
        &NoDynamicTools,
        "run_command",
        &serde_json::json!({ "command": "cargo build" }),
        None,
    );
    assert!(build.repository_git_programs().is_empty());
}

#[test]
fn a_call_that_runs_nothing_is_asked_about_under_its_own_line() {
    let arguments = serde_json::json!({ "path": "/w/note.txt" });
    let request = question(&NoDynamicTools, "read_file", &arguments, None);
    assert_eq!(request.label(), "read_file /w/note.txt");
    assert_eq!(request.command(), None);
    assert_eq!(request.tool_arguments_preview(), None);
}

#[test]
fn a_tool_that_arrived_over_a_protocol_shows_what_it_was_given() {
    let arguments = serde_json::json!({ "ticket": "42" });
    let request = question(&Advertising("filed"), "filed", &arguments, None);
    assert_eq!(request.label(), "filed");
    assert_eq!(request.tool_arguments_preview(), Some(arguments.to_string().as_str()));
}

#[test]
fn a_name_nothing_answers_to_shows_nothing_it_was_given() {
    let arguments = serde_json::json!({ "ticket": "42" });
    let request = question(&NoDynamicTools, "filed", &arguments, None);
    assert_eq!(request.label(), "filed");
    assert_eq!(request.tool_arguments_preview(), None);
}

#[test]
fn a_line_supplied_for_a_command_is_asked_without_the_command() {
    let arguments = serde_json::json!({ "command": "cargo build" });
    let request = question(&NoDynamicTools, "run_command", &arguments, Some("vision /w/note.txt"));
    assert_eq!(request.label(), "vision /w/note.txt");
    assert_eq!(request.command(), None);
}

#[test]
fn a_command_that_no_longer_settles_is_never_asked_about() {
    let arguments = serde_json::json!({ "cwd": "/w" });
    let asked = judged(&NoDynamicTools, |judgement| {
        block_on(interactive_permission_request(
            judgement,
            &call_of("run_command", &arguments),
            &arguments,
            7,
            None,
        ))
    });
    assert!(asked.is_err());
}

#[test]
fn an_outcome_nobody_owes_a_question_is_left_alone() {
    let arguments = serde_json::json!({ "path": "/w/note.txt" });
    let prompter = Recording::saying(PromptAnswer::Always);
    let outcome = answered(
        PermissionOutcome::refused(DenialReason::PolicyDenied),
        Some(&prompter),
        "read_file",
        &arguments,
    )
    .expect("an outcome");
    assert_eq!(outcome.denial_reason(), Some(DenialReason::PolicyDenied));
    assert!(prompter.seen.lock().expect("no test panics here").is_empty());
}

#[test]
fn a_question_with_nobody_to_put_it_to_stays_the_refusal_that_names_it() {
    let arguments = serde_json::json!({ "path": "/w/note.txt" });
    let outcome = answered(
        owed(PermissionRequirement::ConfiguredRule, None),
        None,
        "read_file",
        &arguments,
    )
    .expect("an outcome");
    let PermissionOutcome::Refused { requirement, .. } = outcome else {
        panic!("a call nobody can be asked about does not run");
    };
    assert_eq!(requirement, Some(PermissionRequirement::ConfiguredRule));
}

#[test]
fn a_transport_that_cannot_show_anything_leaves_the_refusal_standing() {
    let arguments = serde_json::json!({ "path": "/w/note.txt" });
    let prompter = Recording::unable();
    let outcome = answered(
        owed(PermissionRequirement::ApprovalRequired, Some(a_verdict())),
        Some(&prompter),
        "read_file",
        &arguments,
    )
    .expect("an outcome");
    let PermissionOutcome::Refused {
        requirement,
        auto_review,
        ..
    } = outcome
    else {
        panic!("nothing showed the question, so nothing runs");
    };
    assert_eq!(requirement, Some(PermissionRequirement::ApprovalRequired));
    assert_eq!(auto_review, Some(a_verdict()));
}

#[test]
fn a_transport_that_broke_is_not_an_answer() {
    let arguments = serde_json::json!({ "path": "/w/note.txt" });
    let prompter = Recording::broken();
    let failed = answered(
        owed(PermissionRequirement::ApprovalRequired, None),
        Some(&prompter),
        "read_file",
        &arguments,
    );
    assert!(matches!(failed, Err(CallPromptError::Broken(_))));
}

#[test]
fn allowing_a_call_admits_it_on_the_authority_the_person_gave() {
    let arguments = serde_json::json!({ "path": "/w/note.txt" });
    let prompter = Recording::saying_with(PromptAnswer::Once, "just this one");
    let outcome = answered(
        owed(PermissionRequirement::ApprovalRequired, Some(a_verdict())),
        Some(&prompter),
        "read_file",
        &arguments,
    )
    .expect("an outcome");
    assert_eq!(outcome.human_approval(), HumanApprovalProvenance::Once);
    assert_eq!(outcome.feedback(), Some("just this one"));
    assert_eq!(outcome.auto_review(), Some(&a_verdict()));
    assert!(matches!(
        outcome.execution_authority(),
        Some(ToolExecutionAuthority::Ordinary)
    ));
}

#[test]
fn allowing_a_command_records_how_durably_it_was_allowed() {
    let arguments = serde_json::json!({ "command": "cargo build" });
    let prompter = Recording::saying(PromptAnswer::Always);
    let outcome = answered(
        owed(PermissionRequirement::ApprovalRequired, None),
        Some(&prompter),
        "run_command",
        &arguments,
    )
    .expect("an outcome");
    assert_eq!(outcome.human_approval(), HumanApprovalProvenance::Always);
    let Some(ToolExecutionAuthority::RunCommand(CommandExecutionAuthority::ShellAllowed { source, .. })) =
        outcome.execution_authority()
    else {
        panic!("an allowed command is carried by a shell");
    };
    assert_eq!(*source, ShellAuthorizationSource::InteractiveAlways);
}

#[test]
fn a_refusal_a_person_gave_is_named_as_theirs() {
    let arguments = serde_json::json!({ "path": "/w/note.txt" });
    let prompter = Recording::saying_with(PromptAnswer::Deny, "not that file");
    let outcome = answered(
        owed(PermissionRequirement::ApprovalRequired, None),
        Some(&prompter),
        "read_file",
        &arguments,
    )
    .expect("an outcome");
    assert_eq!(outcome.denial_reason(), Some(DenialReason::UserDenied));
    assert_eq!(outcome.feedback(), Some("not that file"));
}

#[test]
fn a_remembered_answer_offers_the_exact_permission_and_target_for_each_call() {
    let ran = serde_json::json!({ "command": "cargo build" });
    let commanding = Recording::saying(PromptAnswer::Always);
    answered(
        owed(PermissionRequirement::ApprovalRequired, None),
        Some(&commanding),
        "run_command",
        &ran,
    )
    .expect("an outcome");
    assert!(!commanding.asked().1.is_empty());

    let read = serde_json::json!({ "path": "/w/note.txt" });
    let reading = Recording::saying(PromptAnswer::Always);
    answered(
        owed(PermissionRequirement::ApprovalRequired, None),
        Some(&reading),
        "read_file",
        &read,
    )
    .expect("an outcome");
    assert_eq!(reading.asked().1, vec![SessionGrant::new("read", "/w/note.txt")]);
    let mut kept = trogonai_harness_permissions::SessionGrants::new();
    for grant in reading.asked().1 {
        kept.allow(grant);
    }
    assert!(kept.allows(&ToolName::new("read_file").unwrap(), "/w/note.txt"));
    assert!(!kept.allows(&ToolName::new("read_file").unwrap(), "/w/other.txt"));
    assert!(!kept.allows(&ToolName::new("write_file").unwrap(), "/w/note.txt"));
}

#[test]
fn a_remembered_file_approval_does_not_turn_filename_wildcards_into_authority() {
    let arguments = serde_json::json!({ "path": "/w/scope*.txt" });
    let reading = Recording::saying(PromptAnswer::Always);
    answered(
        owed(PermissionRequirement::ApprovalRequired, None),
        Some(&reading),
        "read_file",
        &arguments,
    )
    .expect("an outcome");
    let mut kept = trogonai_harness_permissions::SessionGrants::new();
    for grant in reading.asked().1 {
        kept.allow(grant);
    }
    let kept: trogonai_harness_permissions::SessionGrants =
        serde_json::from_str(&serde_json::to_string(&kept).unwrap()).unwrap();
    assert!(kept.allows(&ToolName::new("read_file").unwrap(), "/w/scope*.txt"));
    assert!(
        !kept.allows(&ToolName::new("read_file").unwrap(), "/w/scope-private.txt"),
        "remembering a literal filename must not approve a different file"
    );
    assert!(!kept.allows(&ToolName::new("write_file").unwrap(), "/w/scope*.txt"));
}

#[test]
fn a_remembered_question_mark_filename_only_authorizes_that_file() {
    let arguments = serde_json::json!({ "path": "/w/scope?.txt" });
    let reading = Recording::saying(PromptAnswer::Always);
    let outcome = answered(
        owed(PermissionRequirement::ApprovalRequired, None),
        Some(&reading),
        "read_file",
        &arguments,
    )
    .expect("an outcome");
    assert_eq!(outcome.human_approval(), HumanApprovalProvenance::Always);
    let mut kept = trogonai_harness_permissions::SessionGrants::new();
    for grant in reading.asked().1 {
        kept.allow(grant);
    }
    let kept: trogonai_harness_permissions::SessionGrants =
        serde_json::from_str(&serde_json::to_string(&kept).unwrap()).unwrap();
    assert!(kept.allows(&ToolName::new("read_file").unwrap(), "/w/scope?.txt"));
    assert!(!kept.allows(&ToolName::new("read_file").unwrap(), "/w/scope1.txt"));
    assert!(!kept.allows(&ToolName::new("write_file").unwrap(), "/w/scope?.txt"));
}

#[test]
fn once_and_always_revalidation_keep_filename_metacharacters_literal() {
    for answer in [PromptAnswer::Once, PromptAnswer::Always] {
        for (target, other) in [
            ("/w/scope*.txt", "/w/scope-private.txt"),
            ("/w/scope?.txt", "/w/scope1.txt"),
        ] {
            let arguments = serde_json::json!({"path": target});
            let prompter = Recording::saying(answer);
            let outcome = answered(
                owed(PermissionRequirement::ApprovalRequired, None),
                Some(&prompter),
                "read_file",
                &arguments,
            )
            .unwrap();
            let authority = outcome.execution_authority().unwrap();
            let local = judged(&NoDynamicTools, |judgement| {
                block_on(trogonai_harness_tooling::exact_approval_grants(
                    judgement,
                    &call_of("read_file", &arguments),
                    &arguments,
                    &trogonai_harness_permissions::SessionGrants::new(),
                    authority,
                ))
                .unwrap()
            });
            assert!(local.allows(&ToolName::new("read_file").unwrap(), target));
            assert!(!local.allows(&ToolName::new("read_file").unwrap(), other));
            assert!(!local.allows(&ToolName::new("write_file").unwrap(), target));
        }
    }
}
