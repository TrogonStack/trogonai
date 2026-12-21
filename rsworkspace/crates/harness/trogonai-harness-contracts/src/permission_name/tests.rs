use super::*;

fn name(raw: &str) -> ToolName {
    ToolName::new(raw).unwrap()
}

#[test]
fn a_bare_name_is_filed_by_the_name_table() {
    for (tool, category) in [
        ("read_file", "read"),
        ("write_file", "edit"),
        ("edit_file", "edit"),
        ("glob_files", "glob"),
        ("grep_files", "grep"),
        ("run_command", "bash"),
        ("skill", "skill"),
        ("install_skill", "skill"),
        ("shell", "terminal"),
        ("shell_session", "terminal"),
        ("web_fetch", "web_fetch"),
        ("edit", "edit"),
        ("write", "write"),
    ] {
        assert_eq!(PermissionName::for_tool(&name(tool)).as_str(), category, "{tool}");
    }
}
