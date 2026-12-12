use trogonai_harness_contracts::{PermissionAction, PermissionTarget, ToolRisk};
use trogonai_harness_types::ToolName;

use super::*;
use crate::rule::PermissionRule;

fn spec(name: &str) -> ToolSpec {
    ToolSpec {
        name: ToolName::new(name).expect("static tool name"),
        description: String::new(),
        input_schema: serde_json::json!({}),
        permission_target: PermissionTarget::default(),
        risk: ToolRisk::ReadOnly,
        permission_category: None,
    }
}

fn projection(entries: &[(&str, &str, PermissionAction)]) -> RuleProjection {
    RuleProjection::new(PermissionRuleSet::new(
        entries
            .iter()
            .map(|(permission, pattern, action)| PermissionRule::new(*permission, *pattern, *action))
            .collect(),
    ))
}

#[test]
fn a_tool_with_no_rules_is_advertised() {
    let projection = RuleProjection::default();
    assert!(projection.advertises(&spec("read_file"), PermissionMode::Auto));
}

#[test]
fn a_wholly_denied_tool_is_hidden() {
    let projection = projection(&[("bash", "*", PermissionAction::Deny)]);
    assert!(!projection.advertises(&spec("run_command"), PermissionMode::Auto));
    assert!(projection.advertises(&spec("read_file"), PermissionMode::Auto));
}

#[test]
fn a_denied_tool_with_one_exact_static_exception_stays_visible() {
    let projection = projection(&[
        ("bash", "*", PermissionAction::Deny),
        ("bash", "git status", PermissionAction::Allow),
    ]);
    assert!(projection.advertises(&spec("run_command"), PermissionMode::Auto));
}

#[test]
fn a_wildcard_shell_allow_keeps_its_reachable_commands_advertised() {
    let projection = projection(&[
        ("bash", "*", PermissionAction::Deny),
        ("bash", "git *", PermissionAction::Allow),
    ]);
    assert_eq!(
        projection
            .rules()
            .decision_for_tool(&spec("run_command").name, "git status", RuleDecision::None,),
        RuleDecision::Allow
    );
    assert!(projection.advertises(&spec("run_command"), PermissionMode::Auto));
}

#[test]
fn a_tool_that_only_ever_asks_is_still_advertised() {
    let projection = projection(&[("bash", "*", PermissionAction::Ask)]);
    assert!(projection.advertises(&spec("run_command"), PermissionMode::Ask));
}

#[test]
fn a_tool_the_provider_runs_is_hidden_by_a_rule_that_would_only_have_asked() {
    let projection = projection(&[("web_search", "web_search", PermissionAction::Ask)]);
    let tool = spec("web_search");
    assert!(
        projection.advertises(&tool, PermissionMode::Auto),
        "a local tool that would ask is still worth offering"
    );
    assert!(
        !projection.advertises_provider_executed(&tool, PermissionMode::Auto),
        "nobody will ever see the prompt this rule asked for"
    );
}

#[test]
fn a_tool_the_provider_runs_is_offered_when_no_rule_stands_in_the_way() {
    let tool = spec("web_search");
    assert!(RuleProjection::default().advertises_provider_executed(&tool, PermissionMode::Auto));

    let allowed = projection(&[("web_search", "web_search", PermissionAction::Allow)]);
    assert!(allowed.advertises_provider_executed(&tool, PermissionMode::Auto));
}

#[test]
fn yolo_offers_a_provider_run_tool_the_rules_would_have_asked_about() {
    let projection = projection(&[("web_search", "web_search", PermissionAction::Ask)]);
    assert!(projection.advertises_provider_executed(&spec("web_search"), PermissionMode::Yolo));
}

#[test]
fn yolo_advertises_what_the_rules_deny() {
    let projection = projection(&[("bash", "*", PermissionAction::Deny)]);
    assert!(projection.advertises(&spec("run_command"), PermissionMode::Yolo));
    assert!(!projection.advertises(&spec("run_command"), PermissionMode::Auto));
}

#[test]
fn a_tool_that_declares_a_category_is_hidden_by_that_category_s_denial() {
    let projection = projection(&[("edit", "*", PermissionAction::Deny)]);
    let declared = ToolSpec {
        permission_category: Some(PermissionName::new("edit")),
        ..spec("write")
    };
    assert!(!projection.advertises(&declared, PermissionMode::Auto));
    assert!(projection.advertises(&spec("write"), PermissionMode::Auto));
}
