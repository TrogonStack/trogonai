use super::*;

use trogonai_harness_contracts::PermissionAction;

use crate::rule::PermissionRule;

fn root() -> WorkspaceRoot {
    WorkspaceRoot::new("/tmp/workspace").expect("a static root")
}

fn rules() -> PermissionRuleSet {
    PermissionRuleSet::new(vec![
        PermissionRule::new("edit", "src/*", PermissionAction::Allow),
        PermissionRule::new("open_url", "*", PermissionAction::Ask),
    ])
}

fn grants() -> SessionGrants {
    let mut grants = SessionGrants::new();
    grants.allow(SessionGrant::new("write_file", "/tmp/workspace/src/app.zig"));
    grants.allow(SessionGrant::new("run_command", "/tmp/workspace::npm test"));
    grants
}

#[test]
fn the_panel_lines_match_the_interactive_body_without_its_framing() {
    let root = root();
    let rules = rules();
    let grants = grants();
    let snapshot = PermissionsSnapshot::new(&root, PermissionMode::Auto, &grants, &rules);

    assert_eq!(snapshot.mode_label(), "auto");
    let from_body: Vec<_> = snapshot
        .render_interactive_body()
        .split("session grants:\n")
        .nth(1)
        .expect("the body lists the grants")
        .lines()
        .map(|line| line.trim_start_matches(" - ").to_owned())
        .collect();
    assert_eq!(snapshot.session_grant_lines(), from_body);

    let none = SessionGrants::new();
    let empty = PermissionsSnapshot::new(&root, PermissionMode::Ask, &none, &rules);
    assert!(empty.session_grant_lines().is_empty());
}

#[test]
fn the_status_text_is_the_one_the_contract_pins_by_hand() {
    let root = root();
    let rules = rules();
    let grants = grants();
    let snapshot = PermissionsSnapshot::new(&root, PermissionMode::Auto, &grants, &rules);

    assert_eq!(
        snapshot.render_text(),
        "[permissions] mode=auto\n\
             [permissions] configured rules:\n\
             \x20- allow edit -> src/*\n\
             \x20- ask open_url -> *\n\
             [permissions] session grants:\n\
             \x20- write_file -> src/app.zig\n\
             \x20- run_command -> /tmp/workspace::npm test\n"
    );
}

#[test]
fn the_status_json_is_the_one_the_contract_pins_by_hand() {
    let root = root();
    let rules = rules();
    let grants = grants();
    let snapshot = PermissionsSnapshot::new(&root, PermissionMode::Auto, &grants, &rules);

    assert_eq!(
        snapshot.render_json(),
        r#"{"kind":"permissions","mode":"auto","grant_count":2,"grant_scope":"session","runtime_grants_available":true,"rules_scope":"persistent_config","rules":[{"permission":"edit","pattern":"src/*","action":"allow"},{"permission":"open_url","pattern":"*","action":"ask"}],"grants":[{"tool_name":"write_file","target_path":"/tmp/workspace/src/app.zig","display_target":"src/app.zig"},{"tool_name":"run_command","target_path":"/tmp/workspace::npm test","display_target":"/tmp/workspace::npm test"}]}"#
    );
}

#[test]
fn asking_for_a_format_renders_that_format() {
    let root = root();
    let rules = rules();
    let grants = grants();
    let snapshot = PermissionsSnapshot::new(&root, PermissionMode::Auto, &grants, &rules);

    assert_eq!(snapshot.render(OutputFormat::Text), snapshot.render_text());
    assert_eq!(snapshot.render(OutputFormat::Json), snapshot.render_json());
}

#[test]
fn a_session_that_decided_nothing_says_so_twice_rather_than_printing_two_headings() {
    let root = root();
    let rules = PermissionRuleSet::default();
    let grants = SessionGrants::new();
    let snapshot = PermissionsSnapshot::new(&root, PermissionMode::Ask, &grants, &rules);

    assert_eq!(
        snapshot.render_text(),
        "[permissions] mode=ask\n\
             [permissions] configured rules: (none)\n\
             [permissions] session grants: (none)\n"
    );
    assert_eq!(
        snapshot.render_interactive_body(),
        "mode=ask\nconfigured rules: (none)\nsession grants: (none)"
    );
}

#[test]
fn a_panel_body_ends_on_its_last_grant_rather_than_on_a_blank_line() {
    let root = root();
    let rules = rules();
    let grants = grants();
    let snapshot = PermissionsSnapshot::new(&root, PermissionMode::Yolo, &grants, &rules);

    assert_eq!(
        snapshot.render_interactive_body(),
        "mode=full access\n\
             configured rules:\n\
             \x20- allow edit -> src/*\n\
             \x20- ask open_url -> *\n\
             session grants:\n\
             \x20- write_file -> src/app.zig\n\
             \x20- run_command -> /tmp/workspace::npm test"
    );
}

#[test]
fn a_runtime_that_cannot_take_grants_says_so_only_where_a_program_reads() {
    let root = root();
    let rules = PermissionRuleSet::default();
    let grants = SessionGrants::new();
    let snapshot = PermissionsSnapshot::new(&root, PermissionMode::Ask, &grants, &rules).without_runtime_grants();

    assert!(snapshot.render_json().contains(r#""runtime_grants_available":false"#));
    assert!(!snapshot.render_text().contains("runtime"));
    assert!(!snapshot.render_interactive_body().contains("runtime"));
}

#[test]
fn a_grant_outside_the_workspace_is_shown_climbing_out_of_it() {
    let root = root();
    let rules = PermissionRuleSet::default();
    let mut grants = SessionGrants::new();
    grants.allow(SessionGrant::new("read", "/etc/hosts"));
    let snapshot = PermissionsSnapshot::new(&root, PermissionMode::Ask, &grants, &rules);

    assert!(
        snapshot.render_text().contains(" - read -> ../../etc/hosts\n"),
        "{}",
        snapshot.render_text()
    );
}

#[test]
fn a_grant_over_the_whole_workspace_is_shown_as_nothing_at_all() {
    // Also kept: `permissionRulePatternForGrant` turns this same case into
    // `*`, and this renderer does not. Naming it here so the blank is a
    // recorded answer rather than a surprise.
    let root = root();
    let rules = PermissionRuleSet::default();
    let mut grants = SessionGrants::new();
    grants.allow(SessionGrant::new("edit", "/tmp/workspace"));
    let snapshot = PermissionsSnapshot::new(&root, PermissionMode::Ask, &grants, &rules);

    assert!(
        snapshot.render_text().contains(" - edit -> \n"),
        "{}",
        snapshot.render_text()
    );
}

#[test]
fn a_pattern_that_is_not_a_path_is_shown_as_written() {
    let root = root();
    let rules = PermissionRuleSet::default();
    let mut grants = SessionGrants::new();
    grants.allow(SessionGrant::new("web_fetch", "example.com"));
    grants.allow(SessionGrant::new("edit", "src/*"));
    let snapshot = PermissionsSnapshot::new(&root, PermissionMode::Ask, &grants, &rules);

    let text = snapshot.render_text();
    assert!(text.contains(" - web_fetch -> example.com\n"), "{text}");
    assert!(text.contains(" - edit -> src/*\n"), "{text}");
}

#[test]
fn a_gate_describes_the_session_grants_and_not_the_stored_ones() {
    let mut session = SessionGrants::new();
    session.allow(SessionGrant::new("edit", "/tmp/workspace/src/app.zig"));
    let mut stored = SessionGrants::new();
    stored.allow(SessionGrant::new("edit", "/tmp/workspace/vendor/lib.zig"));

    let gate = crate::gate::RuleGate::new(rules())
        .with_grants(session)
        .with_local_grants(stored);
    let root = root();
    let text = gate.snapshot(&root, PermissionMode::Auto).render_text();

    assert!(text.contains(" - edit -> src/app.zig\n"), "{text}");
    assert!(!text.contains("vendor"), "{text}");
}

#[test]
fn json_identifies_literal_target_authority() {
    let root = root();
    let rules = PermissionRuleSet::default();
    let mut grants = SessionGrants::new();
    grants.allow(SessionGrant::exact("read", "/tmp/workspace/scope*.txt"));
    grants.allow(SessionGrant::new("read", "/tmp/workspace/scope*.txt"));
    let snapshot = PermissionsSnapshot::new(&root, PermissionMode::Auto, &grants, &rules);
    let encoded: serde_json::Value = serde_json::from_str(&snapshot.render_json()).unwrap();
    assert_eq!(encoded["grants"][0]["target_matching"], "literal");
    assert!(encoded["grants"][1].get("target_matching").is_none());
}
