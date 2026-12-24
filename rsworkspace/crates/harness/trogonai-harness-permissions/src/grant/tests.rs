use super::*;

fn tool(name: &str) -> ToolName {
    ToolName::new(name).expect("static tool name")
}

#[test]
fn a_command_grant_survives_a_change_of_directory() {
    let mut grants = SessionGrants::new();
    grants.allow_call(&tool("run_command"), "/w::git status");

    assert!(grants.allows(&tool("run_command"), "/w::git status"));
    assert!(grants.allows(&tool("run_command"), "/elsewhere::git status"));
}

#[test]
fn a_command_grant_does_not_stretch_to_a_longer_command() {
    let mut grants = SessionGrants::new();
    grants.allow_call(&tool("run_command"), "/w::git status");

    assert!(!grants.allows(&tool("run_command"), "/w::git status --short"));
    assert!(!grants.allows(&tool("run_command"), "/w::npm test"));
}

#[test]
fn glob_characters_in_a_command_are_text_not_pattern() {
    let mut grants = SessionGrants::new();
    grants.allow_call(&tool("run_command"), "/w::printf '*?'");

    assert!(grants.allows(&tool("run_command"), "/w::printf '*?'"));
    assert!(!grants.allows(&tool("run_command"), "/w::printf 'file?'"));
}

#[test]
fn an_explicit_shell_identity_is_kept_whole() {
    let target = "@trogonai-terminal-env:user:9:/bin/zsh::rm -rf build";
    assert!(BashTarget::new(target).is_explicit_identity());
    assert_eq!(BashTarget::new(target).grant_pattern(), target);

    let mut grants = SessionGrants::new();
    grants.allow_call(&tool("run_command"), target);
    assert!(grants.allows(&tool("run_command"), target));
    assert!(
        !grants.allows(&tool("run_command"), "/w::rm -rf build"),
        "an approval bound to one shell does not carry to a bare command"
    );
}

#[test]
fn one_grant_covers_every_tool_in_its_category() {
    let mut grants = SessionGrants::new();
    grants.allow_call(&tool("write_file"), "/w/src/main.rs");

    assert!(grants.allows(&tool("write_file"), "/w/src/main.rs"));
    assert!(grants.allows(&tool("edit_file"), "/w/src/main.rs"));
    assert!(!grants.allows(&tool("read_file"), "/w/src/main.rs"));
}

#[test]
fn a_path_grant_is_a_pattern_and_a_directory_tree_matches_under_it() {
    let mut grants = SessionGrants::new();
    grants.allow(SessionGrant::new("read", "/w/**"));

    assert!(grants.allows(&tool("read_file"), "/w"));
    assert!(grants.allows(&tool("read_file"), "/w/deep/file.rs"));
    assert!(!grants.allows(&tool("read_file"), "/w-other/file.rs"));
}

#[test]
fn a_fetch_grant_names_one_domain() {
    let mut grants = SessionGrants::new();
    grants.allow_call(&tool("web_fetch"), "domain:example.com");

    assert!(grants.allows(&tool("web_fetch"), "domain:example.com"));
    assert!(!grants.allows(&tool("web_fetch"), "domain:example.org"));
    assert!(
        !grants.allows(&tool("web_fetch"), "https://example.com/docs"),
        "a raw url is not a canonical domain pattern and matches nothing"
    );
}

#[test]
fn a_blanket_grant_does_not_reach_web_fetch() {
    let mut grants = SessionGrants::new();
    grants.allow(SessionGrant::new("*", "*"));

    assert!(grants.allows(&tool("read_file"), "/w/anything"));
    assert!(!grants.allows(&tool("web_fetch"), "domain:example.com"));
}

#[test]
fn the_same_approval_twice_is_stored_once() {
    let mut grants = SessionGrants::new();
    grants.allow_call(&tool("run_command"), "/w::git status");
    grants.allow_call(&tool("run_command"), "/other::git status");

    assert_eq!(grants.grants().len(), 1);
}

#[test]
fn a_grant_a_broader_one_already_covers_is_not_kept_beside_it() {
    let mut grants = SessionGrants::new();
    assert!(grants.allow_uncovered(SessionGrant::new("read", "/w/**")));
    assert!(!grants.allow_uncovered(SessionGrant::new("read", "/w/src/main.rs")));
    assert_eq!(grants.grants().len(), 1);
}

#[test]
fn a_grant_nothing_reaches_is_kept_even_where_it_overlaps() {
    let mut grants = SessionGrants::new();
    assert!(grants.allow_uncovered(SessionGrant::new("read", "/w/src/**")));
    assert!(grants.allow_uncovered(SessionGrant::new("read", "/w/tests/**")));
    assert_eq!(grants.grants().len(), 2);
}

#[test]
fn a_command_grant_is_compared_as_text_when_it_names_its_own_permission() {
    let mut grants = SessionGrants::new();
    assert!(grants.allow_uncovered(SessionGrant::new("bash", "git status")));
    assert!(!grants.allow_uncovered(SessionGrant::new("bash", "/elsewhere::git status")));
    assert!(grants.allow_uncovered(SessionGrant::new("bash", "git status --short")));
}

#[test]
fn a_retired_shell_grant_stops_covering_while_other_grants_stand() {
    let mut grants = SessionGrants::new();
    grants.allow(SessionGrant::new("bash", "npm test"));
    grants.allow(SessionGrant::new("bash", "cargo test"));
    grants.allow(SessionGrant::new("read", "/etc/hosts"));
    let current = grants.current(|pattern| pattern != "npm test");
    let bash = tool("run_command");
    assert!(!current.allows(&bash, "/w::npm test"));
    assert!(current.allows(&bash, "/w::cargo test"));
    assert!(current.allows(&tool("read_file"), "/etc/hosts"));
}

#[test]
fn literal_filename_authority_survives_json_and_does_not_cover_an_intentional_glob() {
    for (target, other) in [
        ("/w/scope*.txt", "/w/scope-private.txt"),
        ("/w/scope?.txt", "/w/scope1.txt"),
        (r"/w/name\?.txt", r"/w/name\1.txt"),
    ] {
        let literal = SessionGrant::exact("read", target);
        let pattern = SessionGrant::new("read", target);
        let mut grants = SessionGrants::new();
        grants.allow(literal.clone());
        grants.allow(literal.clone());
        assert_eq!(grants.grants().len(), 1);
        let mut grants: SessionGrants = serde_json::from_str(&serde_json::to_string(&grants).unwrap()).unwrap();
        assert!(grants.allows(&tool("read_file"), target));
        assert!(!grants.allows(&tool("read_file"), other));
        assert!(!grants.allows(&tool("write_file"), target));
        assert!(grants.already_covers(&literal));
        assert!(!grants.already_covers(&pattern));
        assert!(grants.allow_uncovered(pattern.clone()));
        assert_eq!(grants.grants().len(), 2);
        assert!(grants.allows(&tool("read_file"), other));
        let mut patterns = SessionGrants::new();
        patterns.allow(pattern);
        assert!(patterns.already_covers(&literal));
        assert!(patterns.allows(&tool("read_file"), other));
    }
}
