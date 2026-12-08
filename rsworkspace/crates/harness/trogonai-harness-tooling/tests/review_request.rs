#![allow(clippy::expect_used, clippy::panic)]

//! What an automatic reviewer is shown, for each of the three kinds of call.

use std::path::Path;
use std::sync::Arc;

use async_trait::async_trait;
use futures_executor::block_on;
use trogonai_harness_contracts::mutation::MutationInput;
use trogonai_harness_contracts::{
    CapturedCommandHost, PermissionMode, PermissionTarget, Tool, ToolContext, ToolError, ToolOutcome, ToolRisk,
    ToolSpec,
};
use trogonai_harness_host::memory::{MemoryFileSystem, memory_host};
use trogonai_harness_permissions::authorize_prepared;
use trogonai_harness_permissions::classification::{
    Action, Preimage, ProvenBindings, ReviewOrigin, ReviewTurnContext, ToolSchema,
};
use trogonai_harness_permissions::command_effect::TargetOs;
use trogonai_harness_permissions::mutation::FileTargetPreparer;
use trogonai_harness_permissions::target::{CallTarget, CallTargets, TargetRole, WorkspaceTargets};
use trogonai_harness_tooling::{
    CallJudgement, CommandHost, DynamicToolCatalog, MutationBinding, NoDynamicTools, Registry, ReviewSubject,
    ReviewSubjectError, ShellInputInspectionError, ShellInputReviewObserver, ShellInputReviewReceiver, approved_change,
    prepared_mutation,
};
use trogonai_harness_types::{Message, ModelId, SessionId, ToolCall, ToolCallId, ToolName};
use trogonai_harness_workspace::{PathResolver, WorkspaceRoot};

/// A tool that answers only what building a review request asks it.
struct Declared {
    spec: ToolSpec,
    commands: bool,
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
            },
            commands: false,
        }
    }

    const fn running_commands(mut self) -> Self {
        self.commands = true;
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

    fn uses_command_authority(&self, _arguments: &serde_json::Value) -> bool {
        self.commands
    }

    fn captured_command_host(&self) -> CapturedCommandHost {
        CapturedCommandHost::Native
    }
}

/// A protocol advertising one tool, with or without a schema for it.
struct Advertised {
    name: &'static str,
    schema: Option<&'static str>,
}

#[async_trait(?Send)]
impl DynamicToolCatalog for Advertised {
    async fn is_available(&self, name: &ToolName) -> bool {
        name.as_str() == self.name
    }

    async fn schema(&self, name: &ToolName) -> Option<String> {
        if name.as_str() == self.name {
            self.schema.map(str::to_owned)
        } else {
            None
        }
    }
}

fn registry() -> Registry {
    let mut registry = Registry::new();
    for tool in [
        Declared::new("run_command", PermissionTarget::CommandCwd).running_commands(),
        Declared::new("read_file", PermissionTarget::PathExisting),
        Declared::new("shell", PermissionTarget::CommandCwd),
    ] {
        registry
            .register(Arc::new(tool) as Arc<dyn Tool>)
            .expect("distinct names");
    }
    registry
}

struct ShellObserver {
    result: Result<ShellInputReviewReceiver, ShellInputInspectionError>,
}

#[async_trait(?Send)]
impl ShellInputReviewObserver for ShellObserver {
    async fn inspect_input(&self, session_id: &str) -> Result<ShellInputReviewReceiver, ShellInputInspectionError> {
        self.result.clone().map(|mut receiver| {
            receiver.session_id = session_id.to_owned();
            receiver
        })
    }
}

fn files() -> MemoryFileSystem {
    MemoryFileSystem::new()
        .with_directory("/w")
        .with_file("/w/note.txt", "one\n")
}

fn context() -> ToolContext {
    ToolContext {
        cancel: trogonai_harness_host::cancel::CancelToken::new(),
        trace_parent: None,
        host: memory_host(files()),
        session_id: SessionId::new("s1").expect("a static session id"),
        call_id: ToolCallId::new("c1").expect("a static call id"),
        mode: PermissionMode::Auto,
        workspace_roots: vec![std::path::PathBuf::from("/w")],
        home: None,
        tool_result_store: None,
    }
}

fn call(name: &str, arguments: &serde_json::Value) -> ToolCall {
    ToolCall::local(
        ToolCallId::new("q-call").expect("a static call id"),
        ToolName::new(name).expect("a static tool name"),
        arguments.to_string(),
    )
}

/// What the subject of a review is, taken the way admission takes it.
fn subject_of(
    catalog: &dyn DynamicToolCatalog,
    call: &ToolCall,
    arguments: &serde_json::Value,
    file_authorized: bool,
) -> Result<ReviewSubject, ReviewSubjectError> {
    let registry = registry();
    let targets = WorkspaceTargets::new(PathResolver::new(Arc::new(files())));
    let context = context();
    let resolver = PathResolver::new(Arc::new(files()));
    let root = WorkspaceRoot::new("/w").expect("an absolute root");
    let command = CommandHost {
        workspace_root: &root,
        resolver: &resolver,
        target_os: TargetOs::MacOs,
        login_shell: Some(Path::new("/bin/zsh")),
    };
    let judgement = CallJudgement {
        registry: &registry,
        targets: &targets,
        context: &context,
        command: &command,
        dynamic: catalog,
    };
    block_on(ReviewSubject::of(&judgement, call, arguments, file_authorized))
}

fn subject(call: &ToolCall, arguments: &serde_json::Value) -> ReviewSubject {
    subject_of(&NoDynamicTools, call, arguments, false).expect("the call can be reviewed")
}

fn targets() -> CallTargets {
    CallTargets::one(TargetRole::Target, CallTarget::new("/w/note.txt"))
}

#[test]
fn a_command_is_reviewed_as_the_command_line_it_settles_to() {
    let arguments = serde_json::json!({ "command": "cargo test" });
    let asked = call("run_command", &arguments);
    let subject = subject(&asked, &arguments);

    let Action::Command(action) = subject.action(&asked, None).expect("a command needs nothing prepared") else {
        panic!("a run_command call is reviewed as a command");
    };

    assert_eq!(action.command, "cargo test");
    assert_eq!(action.resolved_cwd, "/w");
    assert!(!action.background);
    assert_eq!(action.target_os, TargetOs::MacOs);
}

#[test]
fn a_command_is_escalated_as_a_command() {
    let arguments = serde_json::json!({ "command": "cargo test" });
    let asked = call("run_command", &arguments);

    assert_eq!(
        subject(&asked, &arguments).escalation_reason(),
        "command_requires_approval"
    );
}

#[test]
fn a_command_named_in_a_directory_that_is_not_there_cannot_be_reviewed() {
    let arguments = serde_json::json!({ "command": "cargo test", "cwd": "gone" });
    let asked = call("run_command", &arguments);

    let refused = subject_of(&NoDynamicTools, &asked, &arguments, false)
        .expect_err("the directory has to exist before a command runs in it");

    assert!(matches!(refused, ReviewSubjectError::Subject(_)));
}

#[test]
fn an_ordinary_tool_is_reviewed_as_the_arguments_the_model_wrote() {
    let arguments = serde_json::json!({ "path": "note.txt" });
    let asked = call("read_file", &arguments);
    let subject = subject(&asked, &arguments);

    let Action::Tool(action) = subject.action(&asked, None).expect("nothing is prepared") else {
        panic!("a registered tool that runs no command is reviewed as a tool");
    };

    assert_eq!(action.tool_name.as_str(), "read_file");
    assert_eq!(action.arguments_json, asked.arguments_json);
}

#[test]
fn nonempty_shell_interaction_is_reviewed_with_its_observed_receiver() {
    let arguments = serde_json::json!({
        "action": "interact",
        "session_id": "r-terminal",
        "chars": "yes\n"
    });
    let asked = call("shell", &arguments);
    let registry = registry();
    let workspace_targets = WorkspaceTargets::new(PathResolver::new(Arc::new(files())));
    let context = context();
    let resolver = PathResolver::new(Arc::new(files()));
    let root = WorkspaceRoot::new("/w").expect("an absolute root");
    let command = CommandHost {
        workspace_root: &root,
        resolver: &resolver,
        target_os: TargetOs::MacOs,
        login_shell: Some(Path::new("/bin/zsh")),
    };
    let judgement = CallJudgement {
        registry: &registry,
        targets: &workspace_targets,
        context: &context,
        command: &command,
        dynamic: &NoDynamicTools,
    };
    let observer = ShellObserver {
        result: Ok(ShellInputReviewReceiver {
            session_id: String::new(),
            launch_command: "python3 installer.py".to_owned(),
            cwd: "/w".to_owned(),
            screen: "Continue? [y/N]".to_owned(),
        }),
    };

    let subject = block_on(ReviewSubject::of_with_shell_input_observer(
        &judgement,
        &asked,
        &arguments,
        false,
        Some(&observer),
    ))
    .expect("the receiver can be inspected");
    let Action::ShellInput(action) = subject.action(&asked, None).expect("nothing is prepared") else {
        panic!("interactive shell input has its own review action");
    };
    let receiver = action.receiver.expect("the receiver was observed");
    assert_eq!(action.arguments_json, asked.arguments_json);
    assert_eq!(receiver.session_id, "r-terminal");
    assert_eq!(receiver.launch_command, "python3 installer.py");
    assert_eq!(receiver.cwd, "/w");
    assert_eq!(receiver.screen, "Continue? [y/N]");
}

#[test]
fn shell_input_receiver_failures_are_incomplete_except_for_cancellation() {
    let arguments = serde_json::json!({
        "action": "interact",
        "session_id": "r-terminal",
        "chars": "yes\n"
    });
    let asked = call("shell", &arguments);
    let registry = registry();
    let workspace_targets = WorkspaceTargets::new(PathResolver::new(Arc::new(files())));
    let context = context();
    let resolver = PathResolver::new(Arc::new(files()));
    let root = WorkspaceRoot::new("/w").expect("an absolute root");
    let command = CommandHost {
        workspace_root: &root,
        resolver: &resolver,
        target_os: TargetOs::MacOs,
        login_shell: Some(Path::new("/bin/zsh")),
    };
    let judgement = CallJudgement {
        registry: &registry,
        targets: &workspace_targets,
        context: &context,
        command: &command,
        dynamic: &NoDynamicTools,
    };

    let unavailable = ShellObserver {
        result: Err(ShellInputInspectionError::Unavailable),
    };
    let subject = block_on(ReviewSubject::of_with_shell_input_observer(
        &judgement,
        &asked,
        &arguments,
        false,
        Some(&unavailable),
    ))
    .expect("ordinary inspection failure leaves incomplete evidence");
    let Action::ShellInput(action) = subject.action(&asked, None).expect("action") else {
        panic!("shell input stays shell input");
    };
    assert!(action.receiver.is_none());

    let cancelled = ShellObserver {
        result: Err(ShellInputInspectionError::Cancelled),
    };
    assert!(matches!(
        block_on(ReviewSubject::of_with_shell_input_observer(
            &judgement,
            &asked,
            &arguments,
            false,
            Some(&cancelled),
        )),
        Err(ReviewSubjectError::ShellInputInspectionCancelled)
    ));
}

#[test]
fn only_registered_nonempty_shell_interactions_use_shell_input_review() {
    for arguments in [
        serde_json::json!({"action": "interact", "session_id": "r-terminal", "chars": ""}),
        serde_json::json!({"action": "interact", "session_id": "r-terminal"}),
        serde_json::json!({"action": "inspect", "session_id": "r-terminal", "chars": "x"}),
    ] {
        let asked = call("shell", &arguments);
        assert!(matches!(subject(&asked, &arguments), ReviewSubject::Tool { .. }));
    }

    let arguments = serde_json::json!({"action": "interact", "session_id": "r-terminal", "chars": "x"});
    let asked = call("unregistered_shell", &arguments);
    assert!(matches!(subject(&asked, &arguments), ReviewSubject::Tool { .. }));
}

#[test]
fn a_registered_tool_is_never_missing_a_schema() {
    let arguments = serde_json::json!({ "path": "note.txt" });
    let asked = call("read_file", &arguments);
    let subject = subject(&asked, &arguments);

    let Action::Tool(action) = subject.action(&asked, None).expect("nothing is prepared") else {
        panic!("a registered tool is reviewed as a tool");
    };

    assert_eq!(action.schema, ToolSchema::NotNeeded);
    assert_eq!(subject.escalation_reason(), "tool_requires_approval");
}

#[test]
fn a_tool_that_arrived_over_a_protocol_is_shown_the_schema_it_advertised() {
    let arguments = serde_json::json!({ "query": "trogonai" });
    let asked = call("search_docs", &arguments);
    let catalog = Advertised {
        name: "search_docs",
        schema: Some(r#"{"type":"object"}"#),
    };
    let subject = subject_of(&catalog, &asked, &arguments, false).expect("the call can be reviewed");

    let Action::Tool(action) = subject.action(&asked, None).expect("nothing is prepared") else {
        panic!("a dynamic tool is reviewed as a tool");
    };

    assert_eq!(action.schema, ToolSchema::Known(r#"{"type":"object"}"#));
}

#[test]
fn a_protocol_tool_with_no_schema_leaves_a_hole_in_the_evidence() {
    let arguments = serde_json::json!({ "query": "trogonai" });
    let asked = call("search_docs", &arguments);
    let catalog = Advertised {
        name: "search_docs",
        schema: None,
    };
    let subject = subject_of(&catalog, &asked, &arguments, false).expect("the call can be reviewed");

    let Action::Tool(action) = subject.action(&asked, None).expect("nothing is prepared") else {
        panic!("a dynamic tool is reviewed as a tool");
    };

    assert_eq!(action.schema, ToolSchema::Unavailable);
    assert_eq!(subject.escalation_reason(), "selected_dynamic_mcp_requires_approval");
}

#[test]
fn a_file_mutation_with_nothing_prepared_is_refused_rather_than_guessed_at() {
    let arguments = serde_json::json!({ "path": "note.txt", "content": "two\n" });
    let asked = call("write_file", &arguments);
    let subject = subject_of(&NoDynamicTools, &asked, &arguments, true).expect("a prepared change needs no settling");

    let refused = subject.action(&asked, None).expect_err("there is no change to show");

    assert!(matches!(refused, ReviewSubjectError::FileMutationNotPrepared));
}

#[test]
fn a_file_mutation_is_reviewed_as_the_change_and_not_the_arguments() {
    let arguments = serde_json::json!({ "path": "note.txt", "content": "one\ntwo\n" });
    let asked = call("write_file", &arguments);
    let subject = subject_of(&NoDynamicTools, &asked, &arguments, true).expect("a prepared change needs no settling");

    let files = files();
    let root = WorkspaceRoot::new("/w").expect("an absolute root");
    let input = MutationInput::Write {
        path: "note.txt".to_owned(),
        content: "one\ntwo\n".to_owned(),
    };
    let preparer = FileTargetPreparer::new(Arc::new(files.clone()));
    let policy =
        authorize_prepared(block_on(preparer.prepare(&root, &input)).expect("the path resolves inside the workspace"));
    let change = block_on(approved_change(&files, &input, &policy)).expect("the file can be read");
    let prepared = prepared_mutation(
        &change,
        MutationBinding::new("q-call", &asked.arguments_json),
        &input,
        policy,
    )
    .expect("the change can be shown");

    let Action::FileMutation(action) = subject.action(&asked, Some(&prepared)).expect("the change is prepared") else {
        panic!("an authorized write is reviewed as a file mutation");
    };

    assert_eq!(action.display_path, "note.txt");
    assert_eq!(action.preimage, Preimage::Present);
    assert_eq!(action.review.additions(), 1);
    assert_eq!(subject.escalation_reason(), "tool_requires_approval");
}

#[test]
fn a_request_carries_the_turn_the_call_was_asked_on() {
    let arguments = serde_json::json!({ "command": "cargo test" });
    let asked = call("run_command", &arguments);
    let subject = subject(&asked, &arguments);
    let pending = Message::assistant(None, Vec::new());
    let model = ModelId::new("openai/gpt-5").expect("a static model");
    let id = ToolCallId::new("q-call").expect("a static call id");
    let targets = targets();

    let request = subject
        .request(
            &asked,
            None,
            ReviewTurnContext {
                model: &model,
                pending_assistant: &pending,
                target_call_id: &id,
                origin: ReviewOrigin::Root,
                review_attempt_available: true,
                trusted_root_context: "Run the tests.",
                current_turn_untrusted_messages: &[],
                current_root_request: "Run the tests.",
                calls: trogonai_harness_permissions::review_calls::ReviewCalls::unrecorded(),
            },
            &targets,
            ProvenBindings::default(),
        )
        .expect("a command needs nothing prepared");

    assert_eq!(request.targets.count(), 1);
}
