use trogonai_harness_contracts::{CommandEnvironment, PermissionAction, ShellProfile};
use trogonai_harness_types::ToolName;

use super::*;
use crate::rule::PermissionRule;

fn root() -> WorkspaceRoot {
    WorkspaceRoot::new("/w").expect("an absolute root")
}

fn tool(name: &str) -> ToolName {
    ToolName::new(name).expect("a valid tool name")
}

fn matched(tool_name: &str, target: &str, kind: TargetKind) -> String {
    RuleMatchPattern::for_target(&root(), &tool(tool_name), &CallTarget::new(target), kind)
        .as_str()
        .to_owned()
}

#[test]
fn a_path_inside_the_workspace_is_matched_as_a_relative_pattern() {
    assert_eq!(
        matched("read_file", "/w/src/main.rs", TargetKind::ExistingPath),
        "src/main.rs"
    );
    assert_eq!(matched("read_file", "/w", TargetKind::ExistingPath), ".");
    assert_eq!(
        matched("read_file", "/elsewhere/a.txt", TargetKind::ExistingPath),
        "/elsewhere/a.txt"
    );
}

#[test]
fn a_shell_target_is_matched_as_the_command_alone() {
    assert_eq!(
        matched("run_command", "/w/sub::npm test", TargetKind::CommandCwd),
        "npm test"
    );
}

#[test]
fn a_shell_target_that_names_its_shell_is_matched_as_the_command_too() {
    let identity = CommandEnvironment::shell(ShellProfile::User, "/bin/zsh").permission_identity("npm test");
    assert_eq!(
        matched(
            "run_command",
            &format!("/w::{}", identity.as_str()),
            TargetKind::CommandCwd
        ),
        "npm test"
    );
}

#[test]
fn a_domain_is_matched_as_it_stands() {
    assert_eq!(
        matched("web_fetch", "domain:example.com", TargetKind::Url),
        "domain:example.com"
    );
}

#[test]
fn a_tool_that_names_nothing_is_matched_by_its_own_name() {
    assert_eq!(matched("web_search", "web_search", TargetKind::None), "web_search");
}

#[test]
fn a_rule_written_the_way_a_person_writes_one_settles_a_shell_call() {
    let rules = PermissionRuleSet::new(vec![PermissionRule::new("bash", "npm test", PermissionAction::Allow)]);
    let identity = CommandEnvironment::shell(ShellProfile::User, "/bin/zsh").permission_identity("npm test");

    assert_eq!(
        rule_decision_for(
            &rules,
            &root(),
            &tool("run_command"),
            &CallTarget::new(format!("/w::{}", identity.as_str())),
            TargetKind::CommandCwd,
        ),
        RuleDecision::Allow
    );
}

#[test]
fn a_rule_naming_a_relative_path_settles_a_call_that_resolved_absolutely() {
    let rules = PermissionRuleSet::new(vec![PermissionRule::new("read", "src/**", PermissionAction::Deny)]);

    assert_eq!(
        rule_decision_for(
            &rules,
            &root(),
            &tool("read_file"),
            &CallTarget::new("/w/src/main.rs"),
            TargetKind::ExistingPath,
        ),
        RuleDecision::Deny
    );
}

#[test]
fn nothing_is_said_about_a_target_no_rule_names() {
    assert_eq!(
        rule_decision_for(
            &PermissionRuleSet::default(),
            &root(),
            &tool("read_file"),
            &CallTarget::new("/w/src/main.rs"),
            TargetKind::ExistingPath,
        ),
        RuleDecision::None
    );
}
