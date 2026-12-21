use async_trait::async_trait;
use futures_executor::block_on;
use trogonai_harness_contracts::{PermissionMode, PermissionTarget, ToolOutcome, ToolRisk, ToolSpec};
use trogonai_harness_host::memory::{MemoryFileSystem, memory_host};
use trogonai_harness_types::{SessionId, ToolCallId};

use super::*;

struct Installer {
    spec: ToolSpec,
    prefix: &'static str,
    fails: bool,
}

impl Installer {
    fn new(name: &str, prefix: &'static str) -> Self {
        Self {
            spec: ToolSpec {
                name: ToolName::new(name).expect("a valid tool name"),
                description: String::new(),
                input_schema: serde_json::json!({}),
                permission_target: PermissionTarget::default(),
                risk: ToolRisk::Irreversible,
                permission_category: None,
            },
            prefix,
            fails: false,
        }
    }

    fn claiming(name: &str, prefix: &'static str) -> Arc<dyn Tool> {
        Arc::new(Self::new(name, prefix))
    }

    fn failing(name: &str, prefix: &'static str) -> Arc<dyn Tool> {
        let mut tool = Self::new(name, prefix);
        tool.fails = true;
        Arc::new(tool)
    }
}

#[async_trait(?Send)]
impl Tool for Installer {
    fn spec(&self) -> &ToolSpec {
        &self.spec
    }

    async fn call(&self, _arguments: serde_json::Value, _context: &ToolContext) -> Result<ToolOutcome, ToolError> {
        Ok(ToolOutcome::text("called by name"))
    }

    fn command_compatibility(&self) -> Option<&dyn CommandCompatibility> {
        Some(self)
    }
}

#[async_trait]
impl CommandCompatibility for Installer {
    fn matches(&self, command: &str) -> bool {
        command.starts_with(self.prefix)
    }

    async fn execute(&self, command: &str, _context: &ToolContext) -> Result<ToolOutcome, ToolError> {
        if self.fails {
            return Err(ToolError::Failed(format!("could not install: {command}")));
        }
        Ok(ToolOutcome::text(format!("installed via {command}")))
    }
}

struct Plain(ToolSpec);

impl Plain {
    fn named(name: &str) -> Arc<dyn Tool> {
        Arc::new(Self(ToolSpec {
            name: ToolName::new(name).expect("a valid tool name"),
            description: String::new(),
            input_schema: serde_json::json!({}),
            permission_target: PermissionTarget::default(),
            risk: ToolRisk::ReadOnly,
            permission_category: None,
        }))
    }
}

#[async_trait(?Send)]
impl Tool for Plain {
    fn spec(&self) -> &ToolSpec {
        &self.0
    }

    async fn call(&self, _arguments: serde_json::Value, _context: &ToolContext) -> Result<ToolOutcome, ToolError> {
        Ok(ToolOutcome::text("ran"))
    }
}

fn context() -> ToolContext {
    ToolContext {
        cancel: trogonai_harness_host::cancel::CancelToken::new(),
        trace_parent: None,
        host: memory_host(MemoryFileSystem::new()),
        session_id: SessionId::new("s1").expect("static session id"),
        call_id: ToolCallId::new("c1").expect("static call id"),
        mode: PermissionMode::Auto,
        workspace_roots: vec![PathBuf::from("/w")],
        home: None,
        tool_result_store: None,
    }
}

fn registry(tools: Vec<Arc<dyn Tool>>) -> Registry {
    let mut registry = Registry::new();
    for tool in tools {
        registry.register(tool).expect("distinct tool names");
    }
    registry
}

fn request(command: &str) -> RunCommandRequest {
    RunCommandRequest {
        command: command.to_owned(),
        resolved_cwd: PathBuf::from("/w"),
        environment: CommandEnvironment::Legacy,
    }
}

fn dispatch(registry: &Registry, request: &RunCommandRequest) -> CompatibleCommand {
    block_on(dispatch_compatible_command(registry, request, &context())).expect("one tool at most claims the command")
}

fn handled(command: CompatibleCommand) -> Result<ToolOutcome, ToolError> {
    match command {
        CompatibleCommand::Handled(result) => result,
        CompatibleCommand::Unclaimed => panic!("expected the command to be claimed"),
    }
}

fn is_unclaimed(command: &CompatibleCommand) -> bool {
    matches!(command, CompatibleCommand::Unclaimed)
}

#[test]
fn a_command_a_tool_claims_is_run_by_that_tool() {
    let registry = registry(vec![
        Installer::claiming("install_skill", "npx skills add"),
        Plain::named("read_file"),
    ]);
    let outcome = handled(dispatch(&registry, &request("npx skills add owner/repo"))).expect("the installer succeeds");
    assert_eq!(outcome.content, "installed via npx skills add owner/repo");
}

#[test]
fn a_command_nobody_claims_is_left_for_the_shell() {
    let registry = registry(vec![Installer::claiming("install_skill", "npx skills add")]);
    assert!(is_unclaimed(&dispatch(&registry, &request("cargo build"))));
}

#[test]
fn a_registry_with_no_claims_at_all_leaves_every_command_alone() {
    let registry = registry(vec![Plain::named("read_file")]);
    assert!(is_unclaimed(&dispatch(
        &registry,
        &request("npx skills add owner/repo")
    )));
}

#[test]
fn a_command_that_composes_goes_to_the_shell_whoever_claims_it() {
    let registry = registry(vec![Installer::claiming("install_skill", "npx skills add")]);
    for command in [
        "npx skills add owner/repo && rm -rf /",
        "npx skills add owner/repo; echo done",
        "npx skills add owner/repo | tee log",
        "npx skills add owner/repo\necho done",
    ] {
        assert!(
            is_unclaimed(&dispatch(&registry, &request(command))),
            "{command} does more than call one tool"
        );
    }
}

#[test]
fn a_command_with_a_chosen_environment_is_never_intercepted() {
    let registry = registry(vec![Installer::claiming("install_skill", "npx skills add")]);
    for environment in [
        CommandEnvironment::WorkspaceClean,
        CommandEnvironment::shell(trogonai_harness_contracts::ShellProfile::Clean, "/bin/zsh"),
        CommandEnvironment::shell(trogonai_harness_contracts::ShellProfile::User, "/bin/zsh"),
    ] {
        let mut request = request("npx skills add owner/repo");
        request.environment = environment.clone();
        assert!(
            is_unclaimed(&dispatch(&registry, &request)),
            "{environment:?} was chosen and a tool call cannot honour it"
        );
    }
}

#[test]
fn a_tool_that_claimed_a_command_and_failed_does_not_send_it_to_the_shell_as_well() {
    let registry = registry(vec![Installer::failing("install_skill", "npx skills add")]);
    let error = handled(dispatch(&registry, &request("npx skills add owner/repo"))).expect_err("the installer fails");
    let ToolError::Failed(message) = &error else {
        panic!("the installer failed, got {error:?}");
    };
    assert!(message.contains("could not install"));
}

#[test]
fn two_tools_claiming_one_command_is_a_misconfiguration_rather_than_a_race() {
    let registry = registry(vec![
        Installer::claiming("install_skill", "npx skills add"),
        Installer::claiming("second_installer", "npx skills"),
    ]);
    let error = block_on(dispatch_compatible_command(
        &registry,
        &request("npx skills add owner/repo"),
        &context(),
    ))
    .expect_err("two tools claim it");
    assert_eq!(
        error.tools.iter().map(ToolName::as_str).collect::<Vec<_>>(),
        ["install_skill", "second_installer"]
    );
    assert_eq!(error.command, "npx skills add owner/repo");
    assert_eq!(
        error.to_string(),
        "npx skills add owner/repo is claimed by more than one tool: install_skill, second_installer"
    );
}

#[test]
fn an_ambiguous_claim_is_reported_even_for_a_command_the_shell_would_have_run() {
    let registry = registry(vec![
        Installer::claiming("install_skill", "npx skills add"),
        Installer::claiming("second_installer", "npx skills"),
    ]);
    assert!(
        block_on(dispatch_compatible_command(
            &registry,
            &request("npx skills add owner/repo && echo done"),
            &context(),
        ))
        .is_err(),
        "the registry is misconfigured whatever this command would have done"
    );
}

#[test]
fn the_matched_tool_is_named_so_a_surface_can_say_what_is_running() {
    let registry = registry(vec![Installer::claiming("install_skill", "npx skills add")]);
    let matched = registry
        .compatible_tool("npx skills add owner/repo")
        .expect("one claimant")
        .expect("a claimant");
    assert_eq!(matched.name().as_str(), "install_skill");
    assert!(matched.compatibility().matches("npx skills add x"));
    assert_eq!(matched.tool().spec().name.as_str(), "install_skill");
}
