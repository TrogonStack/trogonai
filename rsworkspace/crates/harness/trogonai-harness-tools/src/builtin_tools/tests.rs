use std::borrow::Cow;
use trogonai_harness_contracts::schema::capped_schema_descriptions;
use trogonai_harness_types::ToolName;

use super::*;

fn name(text: &str) -> ToolName {
    ToolName::new(text).expect("a name a tool may have")
}

#[test]
fn no_shipped_tool_describes_an_argument_in_more_than_a_provider_is_sent() {
    // A cut argument description is one whose end a model never reads, so
    // a shipped tool that needs the cap applied is a shipped tool saying
    // something to nobody.
    let tools = builtin_tools("/managed/skills");
    let cut: Vec<&str> = tools
        .iter()
        .filter(|tool| matches!(capped_schema_descriptions(&tool.spec().input_schema), Cow::Owned(_)))
        .map(|tool| tool.spec().name.as_str())
        .collect();

    assert_eq!(cut, Vec::<&str>::new());
}

#[test]
fn the_shipped_tools_stay_in_the_order_the_product_declares_them() {
    let tools = builtin_tools("/managed/skills");
    let names: Vec<&str> = tools.iter().map(|tool| tool.spec().name.as_str()).collect();

    assert_eq!(
        names,
        [
            "file_info",
            "memory",
            "semantic_search",
            "open_file",
            "skill",
            "read_tool_result",
        ]
    );
}

#[test]
fn no_shipped_tool_shadows_another() {
    let registry = builtin_registry("/managed/skills");

    assert_eq!(registry.len(), builtin_tools("/managed/skills").len());
}

#[test]
fn a_tool_that_changes_the_workspace_is_never_mistaken_for_one_that_reads() {
    let read_only = read_only_tools();

    for tool_name in ["write_file", "edit_file", "delete_file", "rename_file"] {
        assert!(!read_only.contains(&name(tool_name)));
    }
}

#[test]
fn the_skill_tool_reads_from_the_directory_a_managed_install_writes_to() {
    let registry = builtin_registry("/managed/skills");

    assert!(registry.get(&name("skill")).is_some());
}

/// Neither `terminal` nor `shell` is in [`builtin_tools`]: both "join the registry where a
/// runtime is assembled" (this module's own doc comment), which for `shell` is
/// [`crate::shell::ShellTool`] added additively the same way its production call sites in
/// `trogonai-harness-cli` do.
#[test]
fn shell_is_reachable_by_lookup_where_terminal_no_longer_is() {
    let mut registry = builtin_registry("/managed/skills");
    #[expect(
        clippy::arc_with_non_send_sync,
        reason = "shell carries a terminal owner seam that is not Send/Sync on an ACP host"
    )]
    let shell = Arc::new(crate::shell::ShellTool::new());
    registry.register(shell).expect("shell has a distinct shipped name");

    assert!(
        registry.get(&name("terminal")).is_none(),
        "terminal is not registered anywhere any more"
    );
    assert!(
        registry.get(&name("shell")).is_some(),
        "shell is what terminal was replaced with"
    );
}

#[derive(Debug)]
struct NoCommands;

#[async_trait::async_trait]
impl crate::terminal::CapturedCommands for NoCommands {
    async fn execute(
        &self,
        _command: crate::terminal::CapturedCommand,
    ) -> Result<trogonai_harness_contracts::ToolOutcome, trogonai_harness_contracts::ToolError> {
        Err(trogonai_harness_contracts::ToolError::Failed(
            "nothing runs commands here".to_owned(),
        ))
    }
}

/// Every tool this crate can build without a host behind it: the shipped table, every shell,
/// and the tools a runtime adds where it is assembled.
#[expect(
    clippy::arc_with_non_send_sync,
    reason = "the registry holds tools as Arc and several are not Send/Sync on an ACP host"
)]
fn every_buildable_tool() -> Vec<Arc<dyn Tool>> {
    let mut tools = builtin_tools("/managed/skills");
    tools.extend([
        Arc::new(crate::shell::ShellTool::new()) as Arc<dyn Tool>,
        Arc::new(crate::shell::ShellTool::new().session()),
        Arc::new(crate::browser_shell::BrowserWorkspaceShell::new(Arc::new(NoCommands))),
        Arc::new(crate::subagent::SubagentTool::new()),
        Arc::new(crate::web_search::WebSearchTool::new()),
        Arc::new(crate::web_fetch::WebFetchTool::new()),
        Arc::new(crate::mcp_run_script::McpRunScriptTool::new()),
        Arc::new(crate::mcp_meta::McpSearchToolsTool::new()),
        Arc::new(crate::mcp_meta::McpSelectToolTool::new()),
        Arc::new(crate::mcp_meta::McpFeaturesTool::new()),
    ]);
    tools
}

/// Argument shapes a command tool would spend command authority on.
fn command_shaped_arguments() -> [serde_json::Value; 5] {
    [
        serde_json::json!({"action": "run", "command": "true"}),
        serde_json::json!({"action": "run", "command": "true", "tty": true}),
        serde_json::json!({"action": "exec", "command": "true"}),
        serde_json::json!({"command": "true"}),
        serde_json::json!({}),
    ]
}

/// Approval, review, admission, history projection and ACP presentation ask
/// [`trogonai_harness_types::command_tool`] whether a call runs commands. A tool that spends
/// command authority under a name that classifier does not know would skip all of them.
#[test]
fn every_tool_that_runs_commands_is_known_to_the_command_tool_classifier() {
    use trogonai_harness_types::command_tool::{CommandTool, is_command_tool};

    let mut command_tools = Vec::new();
    for tool in every_buildable_tool() {
        let tool_name = tool.spec().name.as_str().to_owned();
        let runs_commands = command_shaped_arguments()
            .iter()
            .any(|arguments| tool.uses_command_authority(arguments));
        if runs_commands {
            assert!(
                is_command_tool(&tool_name),
                "`{tool_name}` runs commands but trogonai_harness_types::command_tool does not know it"
            );
            assert!(tool.requires_approval(), "`{tool_name}` runs commands without approval");
        }
        if is_command_tool(&tool_name) {
            command_tools.push(tool_name);
        }
    }

    // Every current command tool is built here, so a new one cannot be registered with the
    // classifier and never checked against what it does.
    for tool in CommandTool::ALL.into_iter().filter(|tool| tool.is_shell()) {
        assert!(
            command_tools.iter().any(|name| name == tool.name()),
            "`{}` is a current command tool that no test here builds",
            tool.name()
        );
    }
}
