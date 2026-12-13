use super::*;

#[test]
fn every_command_tool_is_found_by_its_own_name() {
    for tool in CommandTool::ALL {
        assert_eq!(CommandTool::of(tool.name()), Some(tool));
        assert!(is_command_tool(tool.name()));
    }
}

#[test]
fn shell_is_a_shell_tool_and_a_terminal_executor() {
    assert!(is_shell_tool("shell"));
    assert!(is_terminal_executor_tool("shell"));
    assert_eq!(CommandTool::shell_names().collect::<Vec<_>>(), ["shell"]);
}

#[test]
fn legacy_tools_run_commands_but_are_not_shell_tools() {
    assert!(is_command_tool("terminal"));
    assert!(is_command_tool("run_command"));
    assert!(!is_shell_tool("terminal"));
    assert!(!is_shell_tool("run_command"));
    assert!(is_terminal_executor_tool("terminal"));
    assert!(!is_terminal_executor_tool("run_command"));
}

#[test]
fn other_names_are_not_command_tools() {
    for name in ["", "Shell", "shell ", "read_file", "subagent", "bash"] {
        assert!(!is_command_tool(name), "{name:?}");
        assert!(!is_shell_tool(name), "{name:?}");
        assert!(!is_terminal_executor_tool(name), "{name:?}");
    }
}
