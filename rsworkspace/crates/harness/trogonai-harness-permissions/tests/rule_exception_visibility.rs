//! Guards advertisement against hiding tools whose stored exceptions still apply.

use trogonai_harness_contracts::{
    PermissionAction, PermissionMode, PermissionTarget, RuleDecision, ToolAdvertisement, ToolRisk, ToolSpec,
};
use trogonai_harness_permissions::{PermissionName, PermissionRule, PermissionRuleSet, RuleProjection};
use trogonai_harness_types::ToolName;

fn tool(name: &str) -> ToolName {
    ToolName::new(name).expect("a valid tool name")
}

fn spec(name: &str) -> ToolSpec {
    ToolSpec {
        name: tool(name),
        description: String::new(),
        input_schema: serde_json::json!({}),
        permission_target: PermissionTarget::default(),
        risk: ToolRisk::ReadOnly,
        permission_category: None,
    }
}

fn rules(entries: &[(&str, &str, PermissionAction)]) -> PermissionRuleSet {
    PermissionRuleSet::new(
        entries
            .iter()
            .map(|(permission, pattern, action)| PermissionRule::new(*permission, *pattern, *action))
            .collect(),
    )
}

fn assert_visibility(rules: &PermissionRuleSet, permission: &str, name: &str, visible: bool) {
    assert_eq!(
        rules.denies_all_targets_for_permission(&PermissionName::new(permission)),
        !visible,
        "permission {permission}, {rules:?}"
    );
    assert_eq!(rules.denies_all_targets_for_tool(&tool(name)), !visible);
    let projection = RuleProjection::new(rules.clone());
    for mode in [PermissionMode::Ask, PermissionMode::Auto] {
        assert_eq!(projection.advertises(&spec(name), mode), visible);
    }
    assert!(projection.advertises(&spec(name), PermissionMode::Yolo));
}

#[test]
fn wildcard_shell_exceptions_advertise_the_commands_they_allow_or_ask_about() {
    for action in [PermissionAction::Allow, PermissionAction::Ask] {
        for (pattern, command) in [
            ("npm *", "npm test"),
            ("git -C * status", "git -C project status"),
            ("npm run test -- --reporter *", "npm run test -- --reporter dot"),
            ("printf 'description: *'", "printf 'description: *'"),
        ] {
            let set = rules(&[("bash", "*", PermissionAction::Deny), ("bash", pattern, action)]);
            assert_eq!(
                set.decision_for_tool(&tool("run_command"), command, RuleDecision::None),
                RuleDecision::from(action),
                "{pattern:?} on {command:?}"
            );
            assert_visibility(&set, "bash", "run_command", true);
        }
    }
}

#[test]
fn narrowing_an_exception_keeps_its_remaining_targets_visible() {
    for action in [PermissionAction::Allow, PermissionAction::Ask] {
        let set = rules(&[
            ("read", "*", PermissionAction::Deny),
            ("read", "a*", action),
            ("read", "a?", PermissionAction::Deny),
        ]);
        assert_eq!(
            set.decision_for_tool(&tool("read_file"), "abc", RuleDecision::None),
            RuleDecision::from(action)
        );
        assert_eq!(
            set.decision_for_tool(&tool("read_file"), "ab", RuleDecision::None),
            RuleDecision::Deny
        );
        assert_visibility(&set, "read", "read_file", true);
    }
}

#[test]
fn a_later_deny_that_covers_the_entire_exception_hides_the_tool() {
    for (permission, name, exception, deny) in [
        ("read", "read_file", "a?", "a?"),
        ("read", "read_file", "ab*", "a*"),
        ("read", "read_file", "docs/sub/**", "docs/**"),
        ("read", "read_file", "docs/sub/file", "docs/**"),
        ("bash", "run_command", "git status", "git *"),
        ("bash", "run_command", "git status*", "git *"),
        ("bash", "run_command", "git *", "git *"),
    ] {
        for action in [PermissionAction::Allow, PermissionAction::Ask] {
            let set = rules(&[
                (permission, "*", PermissionAction::Deny),
                (permission, exception, action),
                (permission, deny, PermissionAction::Deny),
            ]);
            assert_visibility(&set, permission, name, false);
        }
    }
}

#[test]
fn a_directory_tree_exception_keeps_its_root_and_prefix_neighbors_distinct() {
    for (exception, deny, target) in [
        ("docs/**", "docs/*", "docs"),
        ("docs/sub/**", "docs/sub/*", "docs/sub"),
        ("docs-neighbor/**", "docs/**", "docs-neighbor/file"),
        ("a*/**", "a*/*", "a*"),
    ] {
        let set = rules(&[
            ("read", "*", PermissionAction::Deny),
            ("read", exception, PermissionAction::Allow),
            ("read", deny, PermissionAction::Deny),
        ]);
        assert_eq!(
            set.decision_for_tool(&tool("read_file"), target, RuleDecision::None),
            RuleDecision::Allow,
            "{exception:?} minus {deny:?} on {target:?}"
        );
        assert_visibility(&set, "read", "read_file", true);
    }
}

#[test]
fn the_last_rule_can_reopen_an_exception_after_a_covering_deny() {
    for action in [PermissionAction::Allow, PermissionAction::Ask] {
        let set = rules(&[
            ("read", "*", PermissionAction::Deny),
            ("read", "docs/sub/**", PermissionAction::Allow),
            ("read", "docs/**", PermissionAction::Deny),
            ("read", "docs/sub/README", action),
        ]);
        assert_eq!(
            set.decision_for_tool(&tool("read_file"), "docs/sub/README", RuleDecision::None),
            RuleDecision::from(action)
        );
        assert_eq!(
            set.decision_for_tool(&tool("read_file"), "docs/sub/other", RuleDecision::None),
            RuleDecision::Deny
        );
        assert_visibility(&set, "read", "read_file", true);
    }
}

#[test]
fn category_and_tool_rules_share_the_same_visibility_order() {
    let set = rules(&[
        ("edit", "*", PermissionAction::Deny),
        ("write_file", "src/**", PermissionAction::Allow),
        ("edit", "src/private/**", PermissionAction::Deny),
    ]);
    assert!(!set.denies_all_targets_for_tool(&tool("write_file")));
    assert!(set.denies_all_targets_for_tool(&tool("edit_file")));
    assert_eq!(
        set.decision_for_tool(&tool("write_file"), "src/main.rs", RuleDecision::None),
        RuleDecision::Allow
    );
    assert_eq!(
        set.decision_for_tool(&tool("write_file"), "src/private/key", RuleDecision::None),
        RuleDecision::Deny
    );
}

#[test]
fn visibility_does_not_expand_a_shell_wildcard_allow_to_dynamic_commands() {
    let set = rules(&[
        ("bash", "*", PermissionAction::Deny),
        ("bash", "npm *", PermissionAction::Allow),
    ]);
    assert_visibility(&set, "bash", "run_command", true);
    for command in [
        "npm test && touch marker",
        "npm $(whoami)",
        "npm \"$HOME\"",
        "npm test > output",
        "KEY=value npm test",
    ] {
        assert_eq!(
            set.decision_for_tool(&tool("run_command"), command, RuleDecision::None),
            RuleDecision::Deny,
            "{command:?}"
        );
    }
    for pattern in ["npm \"*\"", "npm * && echo done", "KEY=value npm *"] {
        let inert = rules(&[
            ("bash", "*", PermissionAction::Deny),
            ("bash", pattern, PermissionAction::Allow),
        ]);
        assert_visibility(&inert, "bash", "run_command", false);
    }
}

#[test]
fn a_hidden_tool_denies_every_sampled_target_across_ordered_exceptions() {
    let actions = [PermissionAction::Allow, PermissionAction::Ask, PermissionAction::Deny];
    let patterns = ["a*", "a?", "??", "a", "b", "*a", "*b", "a*/**", "a/**", "a/*", "**/??"];
    for (permission, name) in [("read", "read_file"), ("bash", "run_command")] {
        for first in patterns {
            for first_action in actions {
                for second in patterns {
                    for second_action in actions {
                        let set = rules(&[
                            (permission, "*", PermissionAction::Deny),
                            (permission, first, first_action),
                            (permission, second, second_action),
                        ]);
                        if !set.denies_all_targets_for_tool(&tool(name)) {
                            continue;
                        }
                        for target in ["", "a", "b", "aa", "ab", "abc", "a*", "a/b", "a/bc", "a*/b"] {
                            assert_eq!(
                                set.decision_for_tool(&tool(name), target, RuleDecision::None),
                                RuleDecision::Deny,
                                "{name}: {set:?} let {target:?} through"
                            );
                        }
                    }
                }
            }
        }
    }
}
