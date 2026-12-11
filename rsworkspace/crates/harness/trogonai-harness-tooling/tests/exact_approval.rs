#![allow(clippy::expect_used)]

//! What stands for a call a person just approved, when the policy is read again.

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
use trogonai_harness_permissions::command_effect::TargetOs;
use trogonai_harness_permissions::grant::{SessionGrant, SessionGrants};
use trogonai_harness_permissions::mutation::FileTargetPreparer;
use trogonai_harness_permissions::target::WorkspaceTargets;
use trogonai_harness_permissions::{authorize_prepared, structured_file_grant_offer};
use trogonai_harness_tooling::command_admission::{
    AdmissionFingerprint, CommandContext, CommandExecutionAuthority, ShellAuthorizationSource, ToolExecutionAuthority,
    VisionPathExecutionAuthority, VisionPathExecutionTarget,
};
use trogonai_harness_tooling::mutation::FileExecutionAuthorization;
use trogonai_harness_tooling::{CallJudgement, CommandHost, NoDynamicTools, Registry, exact_approval_grants};
use trogonai_harness_types::{FileIdentity, FileKind, SessionId, ToolCall, ToolCallId, ToolName};
use trogonai_harness_workspace::{PathResolver, WorkspaceRoot};

/// A tool that answers only what judging a call asks it.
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
                permission_category: None,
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

fn registry() -> Registry {
    let mut registry = Registry::new();
    for tool in [
        Declared::new("run_command", PermissionTarget::CommandCwd).running_commands(),
        Declared::new("read_file", PermissionTarget::PathExisting),
        Declared::new("vision", PermissionTarget::ToolName),
    ] {
        registry
            .register(Arc::new(tool) as Arc<dyn Tool>)
            .expect("distinct names");
    }
    registry
}

fn files() -> MemoryFileSystem {
    MemoryFileSystem::new()
        .with_directory("/w")
        .with_file("/w/src/lib.rs", "")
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

/// What the local set becomes once the approval is written into it.
fn widened(
    tool: &str,
    arguments: &serde_json::Value,
    local: &SessionGrants,
    authority: &ToolExecutionAuthority<'_>,
) -> SessionGrants {
    let registry = registry();
    let targets = WorkspaceTargets::new(PathResolver::new(Arc::new(files())));
    let context = context();
    let resolver = PathResolver::new(Arc::new(files()));
    let root = WorkspaceRoot::new("/w").expect("an absolute root");
    let host = CommandHost {
        workspace_root: &root,
        resolver: &resolver,
        target_os: TargetOs::MacOs,
        login_shell: Some(Path::new("/bin/zsh")),
    };
    let judgement = CallJudgement {
        registry: &registry,
        targets: &targets,
        context: &context,
        command: &host,
        dynamic: &NoDynamicTools,
    };
    let asked = call(tool, arguments);
    block_on(exact_approval_grants(&judgement, &asked, arguments, local, authority)).expect("the call can be judged")
}

fn name(raw: &str) -> ToolName {
    ToolName::new(raw).expect("a static tool name")
}

#[test]
fn an_approved_read_is_covered_only_for_the_file_that_was_shown() {
    let grants = widened(
        "read_file",
        &serde_json::json!({ "path": "src/lib.rs" }),
        &SessionGrants::new(),
        &ToolExecutionAuthority::Ordinary,
    );

    assert!(grants.allows(&name("read_file"), "/w/src/lib.rs"));
    assert!(!grants.allows(&name("read_file"), "/w/note.txt"));
}

#[test]
fn an_approved_command_is_covered_under_the_authority_it_spends() {
    let arguments = serde_json::json!({ "command": "npm test" });
    let context = CommandContext::new("npm test", "/w", false, TargetOs::MacOs);
    let grants = widened(
        "run_command",
        &arguments,
        &SessionGrants::new(),
        &ToolExecutionAuthority::RunCommand(CommandExecutionAuthority::ShellAllowed {
            fingerprint: AdmissionFingerprint::new(&context),
            source: ShellAuthorizationSource::InteractiveOnce,
        }),
    );

    let judged = widened(
        "run_command",
        &arguments,
        &SessionGrants::new(),
        &ToolExecutionAuthority::Ordinary,
    );
    assert_eq!(grants.grants(), judged.grants());
    assert_eq!(grants.grants().len(), 1);
}

#[test]
fn what_was_already_approved_is_kept() {
    let mut local = SessionGrants::new();
    local.allow(SessionGrant::new("read", "/w/note.txt"));

    let grants = widened(
        "read_file",
        &serde_json::json!({ "path": "src/lib.rs" }),
        &local,
        &ToolExecutionAuthority::Ordinary,
    );

    assert_eq!(grants.grants().len(), 2);
    assert_eq!(grants.grants()[0], SessionGrant::new("read", "/w/note.txt"));
}

#[test]
fn every_file_a_vision_call_was_authorized_to_read_is_covered() {
    let grants = widened(
        "vision",
        &serde_json::json!({ "paths": ["note.txt"] }),
        &SessionGrants::new(),
        &ToolExecutionAuthority::VisionPaths(VisionPathExecutionAuthority {
            targets: vec![VisionPathExecutionTarget {
                canonical_path: "/w/note.txt".to_owned(),
                identity: FileIdentity {
                    birth: trogonai_harness_types::FileBirth::Unreported,
                    device: 1,
                    inode: 2,
                    kind: FileKind::File,
                },
            }],
        }),
    );

    assert!(grants.allows(&name("vision"), "/w/note.txt"));
    assert!(!grants.allows(&name("vision"), "/w/src/lib.rs"));
}

#[test]
fn an_approved_write_is_covered_by_the_offer_the_person_accepted() {
    let root = WorkspaceRoot::new("/w").expect("an absolute root");
    let files = files();
    let input = MutationInput::Write {
        path: "note.txt".to_owned(),
        content: "two\n".to_owned(),
    };
    let preparer = FileTargetPreparer::new(Arc::new(files));
    let policy =
        authorize_prepared(block_on(preparer.prepare(&root, &input)).expect("the path resolves inside the workspace"));
    let offer = structured_file_grant_offer(Some(Path::new("/w")), &name("write_file"), &policy)
        .expect("one write is one approval");
    let expected = offer.grants().to_vec();
    let authorization = FileExecutionAuthorization::new(input, policy).with_grant_offer(offer);

    let grants = widened(
        "read_file",
        &serde_json::json!({ "path": "src/lib.rs" }),
        &SessionGrants::new(),
        &ToolExecutionAuthority::FileMutation(Box::new(authorization)),
    );

    assert_eq!(grants.grants(), expected);
}

#[test]
fn a_write_with_no_offer_to_accept_widens_nothing() {
    let root = WorkspaceRoot::new("/w").expect("an absolute root");
    let input = MutationInput::Write {
        path: "note.txt".to_owned(),
        content: "two\n".to_owned(),
    };
    let preparer = FileTargetPreparer::new(Arc::new(files()));
    let policy =
        authorize_prepared(block_on(preparer.prepare(&root, &input)).expect("the path resolves inside the workspace"));

    let grants = widened(
        "read_file",
        &serde_json::json!({ "path": "src/lib.rs" }),
        &SessionGrants::new(),
        &ToolExecutionAuthority::FileMutation(Box::new(FileExecutionAuthorization::new(input, policy))),
    );

    assert!(grants.is_empty());
}
