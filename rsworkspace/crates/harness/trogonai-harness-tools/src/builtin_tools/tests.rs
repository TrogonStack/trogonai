use std::borrow::Cow;
use trogonai_harness_contracts::schema::capped_schema_descriptions;
use trogonai_harness_types::ToolName;

use super::*;
use trogonai_harness_types::ToolName;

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
