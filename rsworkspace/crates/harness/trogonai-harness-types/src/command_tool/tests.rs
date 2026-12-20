use super::*;

#[test]
fn every_command_tool_is_found_by_its_own_name() {
    for tool in CommandTool::ALL {
        assert_eq!(CommandTool::of(tool.name()), Some(tool));
        assert!(is_command_tool(tool.name()));
    }
}

#[test]
fn shell_and_shell_session_are_shell_tools_and_terminal_executors() {
    for name in ["shell", "shell_session"] {
        assert!(is_command_tool(name), "{name}");
        assert!(is_shell_tool(name), "{name}");
        assert!(is_terminal_executor_tool(name), "{name}");
    }
    assert_eq!(
        CommandTool::shell_names().collect::<Vec<_>>(),
        ["shell", "shell_session"]
    );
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

#[test]
fn shell_input_is_non_empty_text_or_at_least_one_key() {
    for arguments in [
        serde_json::json!({"chars": "y"}),
        serde_json::json!({"keys": ["enter"]}),
        serde_json::json!({"chars": "", "keys": ["ctrl-c"]}),
        serde_json::json!({"chars": "y", "keys": []}),
    ] {
        assert!(carries_shell_input(&arguments), "{arguments}");
    }
    for arguments in [
        serde_json::json!({}),
        serde_json::json!({"chars": "", "keys": []}),
        serde_json::json!({"chars": null, "keys": null}),
    ] {
        assert!(!carries_shell_input(&arguments), "{arguments}");
    }
}
