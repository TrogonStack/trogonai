use trogonai_harness_config::DurablePath;
use trogonai_harness_permissions::PermissionRuleSet;

use super::*;

fn registry(name: &str) -> bool {
    matches!(name, "run_command" | "write_file" | "web_fetch")
}

fn allow(permission: &str, pattern: &str) -> PermissionRule {
    PermissionRule::new(permission, pattern, PermissionAction::Allow)
}

fn local() -> PermissionScope {
    PermissionScope::Local(DurablePath::new("/projects/trogonai").expect("an absolute root"))
}

fn shown(rules: &[PermissionRule]) -> String {
    let mut out = String::new();
    write_allowlist_rule_groups(&mut out, rules);
    out
}

#[test]
fn a_word_is_only_recognized_where_a_word_ends() {
    assert!(starts_with_word("tool read", "tool"));
    assert!(starts_with_word("TOOL\tread", "tool"));
    assert!(starts_with_word("tool", "tool"));
    assert!(!starts_with_word("toolbox read", "tool"));
    assert!(!starts_with_word("too", "tool"));
}

#[test]
fn the_first_word_is_taken_and_the_blanks_around_it_are_not() {
    assert_eq!(split_first_word("  tool   read  "), Some(("tool", "read")));
    assert_eq!(split_first_word("tool"), Some(("tool", "")));
    assert_eq!(split_first_word("   \t "), None);
}

#[test]
fn a_quoted_argument_is_what_was_inside_the_quotes() {
    assert_eq!(quoted_or_rest("  \"git status\"  "), "git status");
    assert_eq!(quoted_or_rest("git status"), "git status");
}

#[test]
fn a_quote_nobody_closed_still_takes_the_rest_of_the_line() {
    assert_eq!(quoted_or_rest("\"git status"), "git status");
    assert_eq!(quoted_or_rest("\""), "");
}

#[test]
fn remembering_a_command_files_it_under_the_shell() {
    let target = parse_allowlist_target("command \"git status\"", registry).expect("a target");
    assert_eq!(target.kind, AllowlistKind::Command);
    assert_eq!(target.category, "bash");
    assert_eq!(target.pattern, "git status");
}

#[test]
fn remembering_a_tool_allows_every_target_of_its_category() {
    let target = parse_allowlist_target("TOOL write_file", registry).expect("a target");
    assert_eq!(target.kind, AllowlistKind::Tool);
    assert_eq!(target.category, "edit");
    assert_eq!(target.pattern, "*");
}

#[test]
fn a_category_no_tool_is_called_is_still_something_to_remember() {
    let target = parse_allowlist_target("tool semantic_search", registry).expect("a target");
    assert_eq!(target.category, "semantic_search");
}

#[test]
fn remembering_a_fetch_domain_stores_the_host_the_way_a_rule_spells_it() {
    let target = parse_allowlist_target("web-fetch-domain Example.COM.", registry).expect("a target");
    assert_eq!(target.kind, AllowlistKind::WebFetchDomain);
    assert_eq!(target.category, WEB_FETCH_PERMISSION);
    assert_eq!(target.pattern, "domain:example.com");
}

#[test]
fn a_url_is_remembered_as_it_was_typed() {
    let target = parse_allowlist_target("url https://example.com/docs", registry).expect("a target");
    assert_eq!(target.kind, AllowlistKind::Url);
    assert_eq!(target.category, "url");
    assert_eq!(target.pattern, "https://example.com/docs");
}

#[test]
fn there_is_nothing_to_remember_about_a_line_that_names_nothing() {
    assert_eq!(parse_allowlist_target("", registry), None);
    assert_eq!(parse_allowlist_target("command", registry), None);
    assert_eq!(parse_allowlist_target("nonsense pattern", registry), None);
    assert_eq!(parse_allowlist_target("tool not_a_tool", registry), None);
    assert_eq!(parse_allowlist_target("web-fetch-domain not a host", registry), None);
}

#[test]
fn a_fetch_is_allowed_by_domain_and_never_by_the_whole_tool() {
    assert!(is_known_allowlist_tool("web_fetch", registry));
    assert_eq!(parse_allowlist_target("tool web_fetch", registry), None);
}

#[test]
fn a_reset_scope_may_be_named_in_the_singular_or_the_plural() {
    assert_eq!(
        parse_allowlist_reset_scope("  Commands "),
        Some(AllowlistResetScope::Commands)
    );
    assert_eq!(
        parse_allowlist_reset_scope("command"),
        Some(AllowlistResetScope::Commands)
    );
    assert_eq!(
        parse_allowlist_reset_scope("web-fetch-domain"),
        Some(AllowlistResetScope::WebFetchDomains)
    );
    assert_eq!(parse_allowlist_reset_scope(""), None);
    assert_eq!(parse_allowlist_reset_scope("everything"), None);
}

#[test]
fn every_reset_scope_is_read_back_in_the_plural() {
    assert_eq!(allowlist_reset_scope_label(AllowlistResetScope::All), "all");
    assert_eq!(allowlist_reset_scope_label(AllowlistResetScope::Commands), "commands");
    assert_eq!(allowlist_reset_scope_label(AllowlistResetScope::Tools), "tools");
    assert_eq!(allowlist_reset_scope_label(AllowlistResetScope::Urls), "urls");
    assert_eq!(
        allowlist_reset_scope_label(AllowlistResetScope::WebFetchDomains),
        "web-fetch-domains"
    );
}

#[test]
fn asking_to_see_the_rules_without_saying_which_asks_for_the_ones_in_force() {
    assert_eq!(parse_allowlist_view("   "), Some(AllowlistView::Effective));
    assert_eq!(parse_allowlist_view("EFFECTIVE"), Some(AllowlistView::Effective));
    assert_eq!(parse_allowlist_view("local"), Some(AllowlistView::Local));
    assert_eq!(parse_allowlist_view("user"), Some(AllowlistView::User));
    assert_eq!(parse_allowlist_view("theirs"), None);
}

#[test]
fn a_persons_own_rules_are_said_to_be_shadowed_only_when_a_workspace_states_its_own() {
    let views = PermissionSourceViews {
        user: Some(PermissionRuleSet::new(vec![allow("read", "*")])),
        local: Some(PermissionRuleSet::default()),
    };
    assert_eq!(
        permission_shadow_label(&views, &PermissionScope::User),
        Some("local settings")
    );
    assert_eq!(permission_shadow_label(&views, &local()), None);
}

#[test]
fn nothing_shadows_rules_that_were_never_written() {
    let views = PermissionSourceViews {
        user: Some(PermissionRuleSet::default()),
        local: Some(PermissionRuleSet::default()),
    };
    assert_eq!(permission_shadow_label(&views, &PermissionScope::User), None);

    let unshadowed = PermissionSourceViews {
        user: Some(PermissionRuleSet::new(vec![allow("read", "*")])),
        local: None,
    };
    assert_eq!(permission_shadow_label(&unshadowed, &PermissionScope::User), None);
}

#[test]
fn a_set_that_only_refuses_things_has_nothing_to_show() {
    let rules = [PermissionRule::new("read", "*", PermissionAction::Deny)];
    assert!(!has_allowlist_rules(&rules));
    assert_eq!(shown(&rules), "");
}

#[test]
fn a_fetch_rule_written_by_hand_is_shown_only_once_it_names_a_host() {
    let malformed = [allow(WEB_FETCH_PERMISSION, "example.com")];
    assert!(!has_allowlist_rules(&malformed));

    let canonical = [allow(WEB_FETCH_PERMISSION, "domain:example.com")];
    assert!(has_allowlist_rules(&canonical));
    assert_eq!(shown(&canonical), "  web-fetch domains:\n    domain:example.com\n");
}

#[test]
fn the_sections_are_shown_in_one_order_however_the_rules_were_written() {
    let rules = [
        allow(WEB_FETCH_PERMISSION, "domain:example.com"),
        allow("url", "https://example.com"),
        allow("bash", "git status"),
        allow("skill", "*"),
    ];
    assert_eq!(
        shown(&rules),
        concat!(
            "  tools:\n",
            "    skill: *\n",
            "  commands:\n",
            "    git status\n",
            "  urls:\n",
            "    https://example.com\n",
            "  web-fetch domains:\n",
            "    domain:example.com\n",
        )
    );
}

#[test]
fn everything_allowed_under_one_name_is_shown_on_that_names_line() {
    let rules = [allow("bash", "git status"), allow("skill", "*"), allow("bash", "ls")];
    assert_eq!(
        shown(&rules),
        concat!("  tools:\n", "    skill: *\n", "  commands:\n", "    git status, ls\n",)
    );
}

#[test]
fn allowing_every_path_of_a_path_tool_is_shown_as_the_workspace() {
    let rules = [allow("read", "*"), allow("skill", "*")];
    assert_eq!(
        shown(&rules),
        concat!("  tools:\n", "    read: workspace\n", "    skill: *\n")
    );
}

#[test]
fn a_change_says_what_it_was_about_and_which_file_it_landed_in() {
    let target = parse_allowlist_target("command \"git status\"", registry).expect("a target");
    assert_eq!(
        allowlist_change_notice("remembered", &target, &local(), ""),
        "remembered command: \"git status\" (scope=local)"
    );
    assert_eq!(
        allowlist_change_notice("remembered", &target, &PermissionScope::User, "already there"),
        "remembered command: \"git status\" (scope=user); already there"
    );
}

#[test]
fn a_change_about_a_tool_names_the_category_it_was_filed_under() {
    let target = parse_allowlist_target("tool write_file", registry).expect("a target");
    assert_eq!(
        allowlist_change_notice("forgot", &target, &PermissionScope::User, ""),
        "forgot tool edit: \"*\" (scope=user)"
    );
}
