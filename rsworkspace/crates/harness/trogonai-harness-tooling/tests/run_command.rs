#![allow(clippy::expect_used)]

//! What a permission answer about a command is given for.

use std::path::Path;
use std::sync::Arc;

use async_trait::async_trait;
use futures_executor::block_on;
use trogonai_harness_contracts::{
    CapturedCommandHost, CommandEnvironment, PermissionTarget, ShellProfile, Tool, ToolContext, ToolError, ToolOutcome,
    ToolRisk, ToolSpec,
};
use trogonai_harness_host::memory::MemoryFileSystem;
use trogonai_harness_permissions::command_effect::TargetOs;
use trogonai_harness_tooling::command_admission::CommandContext;
use trogonai_harness_tooling::{CommandHost, Registry, RunCommandError, run_command_context};
use trogonai_harness_types::ToolName;
use trogonai_harness_workspace::{PathResolver, WorkspaceRoot};

/// A tool whose calls run commands, on one machine or the other.
struct Shell {
    spec: ToolSpec,
    captured_host: CapturedCommandHost,
    commands: bool,
}

impl Shell {
    fn new(name: &str, captured_host: CapturedCommandHost) -> Self {
        Self {
            spec: ToolSpec {
                name: ToolName::new(name).expect("a static tool name"),
                description: String::new(),
                input_schema: serde_json::json!({}),
                risk: ToolRisk::Irreversible,
                permission_target: PermissionTarget::CommandCwd,
                permission_category: None,
            },
            captured_host,
            commands: true,
        }
    }

    const fn managing_sessions_instead(mut self) -> Self {
        self.commands = false;
        self
    }
}

#[async_trait(?Send)]
impl Tool for Shell {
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
        self.captured_host
    }
}

fn registry() -> Registry {
    let mut registry = Registry::new();
    for tool in [
        Shell::new("run_command", CapturedCommandHost::Native),
        Shell::new("browser_command", CapturedCommandHost::WorkspaceClean),
        Shell::new("terminal", CapturedCommandHost::Native).managing_sessions_instead(),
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
        .with_directory("/w/crates")
        .with_directory("/elsewhere")
}

fn root() -> WorkspaceRoot {
    WorkspaceRoot::new("/w").expect("an absolute root")
}

fn decided(
    tool: &str,
    arguments: &serde_json::Value,
    login_shell: Option<&str>,
) -> Result<CommandContext, RunCommandError> {
    let resolver = PathResolver::new(Arc::new(files()));
    let root = root();
    let host = CommandHost {
        workspace_root: &root,
        resolver: &resolver,
        target_os: TargetOs::MacOs,
        login_shell: login_shell.map(Path::new),
    };
    block_on(run_command_context(
        &registry(),
        &ToolName::new(tool).expect("a static tool name"),
        arguments,
        &host,
    ))
}

fn running(command: &str) -> serde_json::Value {
    serde_json::json!({ "command": command })
}

#[test]
fn a_bare_command_is_decided_at_the_workspace_root_under_the_users_shell() {
    let context =
        decided("run_command", &running("npm test"), Some("/bin/zsh")).expect("everything the decision needs is there");

    assert_eq!(context.command, "npm test");
    assert_eq!(context.resolved_cwd, "/w");
    assert!(!context.background);
    assert_eq!(
        context.environment,
        CommandEnvironment::shell(ShellProfile::User, "/bin/zsh")
    );
}

#[test]
fn asking_for_this_directory_is_asking_for_the_workspace_root() {
    let context = decided(
        "run_command",
        &serde_json::json!({ "command": "ls", "cwd": "." }),
        Some("/bin/zsh"),
    )
    .expect("a dot is the root");

    assert_eq!(context.resolved_cwd, "/w");
}

#[test]
fn a_named_directory_is_settled_before_anyone_is_asked() {
    let context = decided(
        "run_command",
        &serde_json::json!({ "command": "ls", "cwd": "crates" }),
        Some("/bin/zsh"),
    )
    .expect("the directory is there");

    assert_eq!(context.resolved_cwd, "/w/crates");
}

#[test]
fn a_command_may_be_decided_about_somewhere_outside_the_workspace() {
    let context = decided(
        "run_command",
        &serde_json::json!({ "command": "ls", "cwd": "/elsewhere" }),
        Some("/bin/zsh"),
    )
    .expect("a command names its own directory");

    assert_eq!(context.resolved_cwd, "/elsewhere");
}

#[test]
fn a_directory_that_is_not_there_is_not_a_decision_anyone_can_make() {
    let refused = decided(
        "run_command",
        &serde_json::json!({ "command": "ls", "cwd": "gone" }),
        Some("/bin/zsh"),
    )
    .expect_err("the directory is not there");

    assert!(matches!(refused, RunCommandError::Resolve(_)));
}

#[test]
fn a_profile_the_call_names_is_the_environment_the_grant_is_bound_to() {
    let context = decided(
        "run_command",
        &serde_json::json!({ "command": "npm test", "profile": "clean" }),
        Some("/bin/zsh"),
    )
    .expect("clean is a profile");

    assert_eq!(
        context.environment,
        CommandEnvironment::shell(ShellProfile::Clean, "/bin/zsh")
    );
}

#[test]
fn a_profile_that_is_not_one_is_refused_rather_than_defaulted() {
    let refused = decided(
        "run_command",
        &serde_json::json!({ "command": "npm test", "profile": "fish" }),
        Some("/bin/zsh"),
    )
    .expect_err("fish is not a profile");

    assert!(matches!(
        refused,
        RunCommandError::InvalidCommandProfile(named) if named == "fish"
    ));
}

#[test]
fn a_machine_with_no_login_shell_settles_no_command_decision() {
    let refused =
        decided("run_command", &running("npm test"), None).expect_err("there is no shell to bind the grant to");

    assert!(matches!(refused, RunCommandError::LoginShell(_)));
}

#[test]
fn a_workspace_tool_ignores_the_directory_and_the_profile_the_call_asked_for() {
    let context = decided(
        "browser_command",
        &serde_json::json!({ "command": "ls", "cwd": "/elsewhere", "profile": "clean" }),
        None,
    )
    .expect("neither the directory nor the shell is the callers to choose");

    assert_eq!(context.resolved_cwd, "/w");
    assert_eq!(context.environment, CommandEnvironment::WorkspaceClean);
}

#[test]
fn a_call_that_spends_no_command_authority_is_not_a_command_decision() {
    let refused = decided(
        "terminal",
        &serde_json::json!({ "command": "npm test" }),
        Some("/bin/zsh"),
    )
    .expect_err("this call manages a session");

    assert!(matches!(refused, RunCommandError::NotRunCommand));
}

#[test]
fn a_tool_nothing_is_registered_under_runs_no_command() {
    let refused =
        decided("nowhere", &running("npm test"), Some("/bin/zsh")).expect_err("nothing is registered under that name");

    assert!(matches!(refused, RunCommandError::NotRunCommand));
}

#[test]
fn a_command_call_without_a_command_is_refused() {
    let refused = decided("run_command", &serde_json::json!({}), Some("/bin/zsh")).expect_err("there is no command");

    assert!(matches!(refused, RunCommandError::InvalidToolArguments(_)));
}

#[test]
fn arguments_that_are_not_an_object_describe_no_command() {
    let refused = decided("run_command", &serde_json::json!("npm test"), Some("/bin/zsh"))
        .expect_err("the arguments are not an object");

    assert!(matches!(refused, RunCommandError::NotAnObject));
}
