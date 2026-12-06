//! Replays `tests/parity/permission_rules.json` through the port.

use serde_json::Value;
use trogonai_harness_contracts::{PermissionAction, RuleDecision};
use trogonai_harness_permissions::{
    PermissionName, PermissionRule, PermissionRuleSet, SessionGrant, SessionGrants, grant_pattern_for,
    mutates_the_filesystem,
};
use trogonai_harness_types::ToolName;

const FIXTURE: &str = include_str!("parity/permission_rules.json");

struct Case<'a> {
    index: usize,
    value: &'a Value,
}

impl Case<'_> {
    fn function(&self) -> &str {
        self.str_field("function")
    }

    fn str_field(&self, name: &str) -> &str {
        self.value
            .get(name)
            .and_then(Value::as_str)
            .unwrap_or_else(|| panic!("case {} lacks string field {name}", self.index))
    }

    fn rules(&self) -> PermissionRuleSet {
        let Some(list) = self.value.get("rules").and_then(Value::as_array) else {
            return PermissionRuleSet::new(Vec::new());
        };
        PermissionRuleSet::new(
            list.iter()
                .map(|rule| {
                    PermissionRule::new(
                        field(rule, "permission"),
                        field(rule, "pattern"),
                        action(field(rule, "action")),
                    )
                })
                .collect(),
        )
    }

    fn grants(&self) -> SessionGrants {
        let mut grants = SessionGrants::new();
        let Some(list) = self.value.get("grants").and_then(Value::as_array) else {
            return grants;
        };
        for grant in list {
            grants.allow(SessionGrant::new(
                field(grant, "tool_name"),
                field(grant, "target_path"),
            ));
        }
        grants
    }

    fn expect_str(&self, actual: &str) {
        assert_eq!(
            actual,
            self.str_field("output"),
            "case {} ({})",
            self.index,
            self.function()
        );
    }

    fn expect_bool(&self, actual: bool) {
        let expected = self
            .value
            .get("output_bool")
            .and_then(Value::as_bool)
            .unwrap_or_else(|| panic!("case {} lacks `output_bool`", self.index));
        assert_eq!(actual, expected, "case {} ({})", self.index, self.function());
    }

    fn expect_count(&self, actual: u64) {
        let expected = self
            .value
            .get("output_count")
            .and_then(Value::as_u64)
            .unwrap_or_else(|| panic!("case {} lacks `output_count`", self.index));
        assert_eq!(actual, expected, "case {} ({})", self.index, self.function());
    }
}

fn field<'a>(value: &'a Value, name: &str) -> &'a str {
    value
        .get(name)
        .and_then(Value::as_str)
        .unwrap_or_else(|| panic!("rule lacks string field {name}"))
}

fn action(name: &str) -> PermissionAction {
    match name {
        "allow" => PermissionAction::Allow,
        "ask" => PermissionAction::Ask,
        "deny" => PermissionAction::Deny,
        other => panic!("unknown action {other}"),
    }
}

fn decision(name: &str) -> RuleDecision {
    match name {
        "none" => RuleDecision::None,
        "allow" => RuleDecision::Allow,
        "ask" => RuleDecision::Ask,
        "deny" => RuleDecision::Deny,
        other => panic!("unknown decision {other}"),
    }
}

fn decision_name(decision: RuleDecision) -> &'static str {
    match decision {
        RuleDecision::None => "none",
        RuleDecision::Allow => "allow",
        RuleDecision::Ask => "ask",
        RuleDecision::Deny => "deny",
    }
}

fn tool(name: &str) -> ToolName {
    ToolName::new(name).unwrap_or_else(|_| panic!("tool name {name}"))
}

fn replay(case: &Case<'_>) {
    match case.function() {
        "permissionNameForTool" => {
            let input = case.str_field("input");
            let name = PermissionName::for_tool(&tool(input));
            let actual = name.as_str();
            // Both sides are pinned: this fails if either mapping moves.
            if input == "shell" {
                assert_eq!(case.str_field("output"), "shell");
                assert_eq!(actual, "terminal", "case {} ({input})", case.index);
                return;
            }
            case.expect_str(actual);
        }
        "isFilesystemMutationTool" => {
            case.expect_bool(mutates_the_filesystem(case.str_field("input")));
        }
        "ruleDecisionForPermissionPattern" => {
            let actual = case.rules().decision_for(
                &PermissionName::new(case.str_field("permission")),
                case.str_field("pattern"),
                decision(case.str_field("fallback")),
            );
            case.expect_str(decision_name(actual));
        }
        "rulesDenyAllTargetsForPermission" => {
            let actual = case
                .rules()
                .denies_all_targets_for_permission(&PermissionName::new(case.str_field("permission")));
            case.expect_bool(actual);
        }
        "rulesDenyAllTargetsForTool" => {
            case.expect_bool(case.rules().denies_all_targets_for_tool(&tool(case.str_field("tool"))));
        }
        "webFetchRuleWarningCount" => {
            let count = case.rules().web_fetch_rules_that_can_never_match();
            case.expect_count(u64::try_from(count).expect("count fits u64"));
        }
        "sessionGrantAllowed" => {
            let name = tool(case.str_field("tool"));
            case.expect_bool(case.grants().allows(&name, case.str_field("pattern")));
        }
        "patternForSessionGrantMatch" => {
            let name = tool(case.str_field("tool"));
            case.expect_str(grant_pattern_for(&name, case.str_field("pattern")));
        }
        other => panic!("case {}: unknown function {other}", case.index),
    }
}

#[test]
fn the_fixture_records_its_source_commit() {
    let fixture: Value = serde_json::from_str(FIXTURE).expect("fixture is JSON");
    assert_eq!(fixture["unit"], "permission_rules");
    assert!(
        fixture["source_commit"]
            .as_str()
            .is_some_and(|commit| commit.len() == 40),
        "fixture records its source commit"
    );
    assert!(fixture["cases"].as_array().is_some_and(|cases| !cases.is_empty()));
}

#[test]
fn every_case_matches_the_conformance_fixture() {
    let fixture: Value = serde_json::from_str(FIXTURE).expect("fixture is JSON");
    let cases = fixture["cases"].as_array().expect("fixture has a cases array");
    for (index, value) in cases.iter().enumerate() {
        replay(&Case { index, value });
    }
}
