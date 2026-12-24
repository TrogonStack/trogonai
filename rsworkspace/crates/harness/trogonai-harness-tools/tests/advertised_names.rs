#![allow(clippy::expect_used)]
//! The file tool names the components register are the names the permission
//! layer keys on.
//!
//! Nothing forces the two to agree. A tool answers to whatever string its spec
//! carries, and every rule, session grant and external-path exemption is looked
//! up by that same string somewhere else entirely. When they drift the tool
//! still runs; it is simply judged as though no rule mentioned it, which is the
//! quiet direction to fail in.

use trogonai_harness_contracts::Tool;
use trogonai_harness_permissions::{PermissionName, reaches_outside_the_workspace};
use trogonai_harness_tools::ShellTool;
use trogonai_harness_types::ToolName;

fn name(text: &str) -> ToolName {
    ToolName::new(text).expect("a name a tool may have")
}

#[test]
fn reading_a_file_is_a_call_that_may_name_a_path_outside_the_workspace() {
    assert!(
        reaches_outside_the_workspace("read_file"),
        "a rule permitting an external read has to be able to match the tool that does it"
    );
}

#[test]
fn listing_a_directory_is_a_call_that_may_name_a_path_outside_the_workspace() {
    assert!(
        reaches_outside_the_workspace("list_files"),
        "the tool lists external directories, so a rule has to be able to match one"
    );
}

#[test]
fn both_mutation_tools_are_judged_under_the_same_permission_name() {
    // `PermissionName::for_tool` maps both onto `edit`, so a stored rule a
    // person wrote for one governs the other. A tool whose name the mapping
    // does not know falls back to its own name, and a rule nobody wrote under
    // that name governs nothing. `is_mutation_tool` and
    // `mutates_the_filesystem` match on these two exact strings too, which is
    // what the components register them under.
    for tool in ["write_file", "edit_file"] {
        assert_eq!(
            PermissionName::for_tool(&name(tool)).as_str(),
            "edit",
            "{tool} is a file mutation and has to be judged as one"
        );
    }
}

#[test]
fn a_shell_call_is_judged_under_the_permission_name_a_terminal_rule_already_uses() {
    // `PermissionName::for_tool` maps `shell` onto `terminal`, so a rule a
    // person wrote under `terminal`, the name the shell tool shipped under
    // before, keeps governing it. Without that arm, `shell` falls through to
    // its own name and every rule written under `terminal` stops matching it.
    let spec = ShellTool::new().spec().clone();
    assert_eq!(
        PermissionName::for_tool(&spec.name).as_str(),
        "terminal",
        "{} has to be judged under the permission name `terminal`",
        spec.name.as_str()
    );
}
