use super::is_script_tool;

#[test]
fn a_script_is_recognised_under_its_current_and_its_retired_name() {
    assert!(is_script_tool("run_script"));
    assert!(is_script_tool("mcp_run_script"));
    for other in ["mcp_run_script_2", "run_scripts", "shell", ""] {
        assert!(!is_script_tool(other), "{other}");
    }
}
