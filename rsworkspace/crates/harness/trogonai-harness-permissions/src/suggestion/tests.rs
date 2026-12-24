use trogonai_harness_types::ToolName;

use super::*;

fn name(raw: &str) -> ToolName {
    ToolName::new(raw).expect("a static tool name")
}

fn offered(tool: &str, target: &str, breadth: &GrantBreadth) -> Vec<(String, String)> {
    suggested_grants(&name(tool), target, breadth)
        .into_iter()
        .map(|grant| (grant.permission.as_str().to_owned(), grant.pattern.as_str().to_owned()))
        .collect()
}

fn breadth(kind: TargetKind, workspace: &str, target: &str) -> GrantBreadth {
    GrantBreadth::resolve(
        kind,
        Some(Path::new(workspace)),
        Path::new(target),
        Path::new(target).parent(),
    )
}

#[test]
fn approving_a_command_offers_only_the_command_permission() {
    assert_eq!(
        offered("bash", "/repo::cargo test", &GrantBreadth::ThisTargetOnly),
        vec![("bash".to_owned(), "cargo test".to_owned())]
    );
}

#[test]
fn a_command_is_never_widened_to_a_directory_even_when_one_is_offered() {
    let tree = GrantBreadth::Workspace(DirectoryTreePattern::for_directory("/repo"));
    assert_eq!(
        offered("bash", "/repo::cargo test", &tree),
        offered("bash", "/repo::cargo test", &GrantBreadth::ThisTargetOnly)
    );
}

#[test]
fn a_read_inside_the_workspace_offers_every_permission_that_only_moves_paths_around() {
    let grants = offered(
        "read",
        "/repo/src/main.rs",
        &breadth(TargetKind::ExistingPath, "/repo", "/repo/src/main.rs"),
    );
    assert_eq!(grants.len(), PATH_ALWAYS_PERMISSIONS.len());
    assert!(grants.iter().all(|(_, pattern)| pattern == "/repo/**"));
    assert_eq!(
        grants
            .iter()
            .map(|(permission, _)| permission.as_str())
            .collect::<Vec<_>>(),
        PATH_ALWAYS_PERMISSIONS
    );
}

#[test]
fn a_read_outside_the_workspace_offers_only_the_directory_holding_the_file() {
    assert_eq!(
        offered(
            "read",
            "/elsewhere/notes.md",
            &breadth(TargetKind::ExistingPath, "/repo", "/elsewhere/notes.md"),
        ),
        vec![("read".to_owned(), "/elsewhere/**".to_owned())]
    );
}

#[test]
fn a_relative_target_outside_the_workspace_is_never_widened() {
    let breadth = GrantBreadth::resolve(
        TargetKind::ExistingPath,
        Some(Path::new("/repo")),
        Path::new("notes.md"),
        Some(Path::new(".")),
    );
    assert_eq!(breadth, GrantBreadth::ThisTargetOnly);
}

#[test]
fn every_path_target_can_offer_a_broad_grant() {
    for kind in [
        TargetKind::ExistingPath,
        TargetKind::OptionalExistingPath,
        TargetKind::CreatedPathParent,
        TargetKind::ExistingPathParent,
    ] {
        assert!(
            matches!(breadth(kind, "/repo", "/repo/a.txt"), GrantBreadth::Workspace(_)),
            "{kind:?} was not widened"
        );
    }
}

#[test]
fn a_call_whose_target_is_not_a_path_is_never_widened_to_a_directory() {
    for kind in [TargetKind::None, TargetKind::CommandCwd, TargetKind::Url] {
        assert_eq!(
            breadth(kind, "/repo", "/repo/src/main.rs"),
            GrantBreadth::ThisTargetOnly,
            "{kind:?} was widened"
        );
    }
}

#[test]
fn every_call_is_offered_at_least_one_answer() {
    for tool in ["read", "write", "bash", "web_fetch", "skill"] {
        assert!(
            !suggested_grants(&name(tool), "anything", &GrantBreadth::ThisTargetOnly).is_empty(),
            "{tool} had nothing to offer"
        );
    }
}

#[test]
fn a_workspace_root_with_a_trailing_separator_is_the_same_offer_as_one_without() {
    let with = DirectoryTreePattern::for_directory("/repo/");
    let without = DirectoryTreePattern::for_directory("/repo");
    assert_eq!(with, without);
    assert_eq!(with.to_string(), "/repo/**");
}

#[test]
fn the_filesystem_root_is_offered_as_the_pattern_that_covers_everything() {
    assert_eq!(DirectoryTreePattern::for_directory("/").to_string(), "/**");
}

#[test]
fn a_this_target_offer_keeps_filename_metacharacters_literal() {
    for (target, other) in [
        ("/w/scope*.txt", "/w/scope-private.txt"),
        ("/w/scope?.txt", "/w/scope1.txt"),
    ] {
        let tool = ToolName::new("read_file").unwrap();
        let offered = suggested_grants(&tool, target, &GrantBreadth::ThisTargetOnly);
        let mut grants = crate::SessionGrants::new();
        for grant in offered {
            grants.allow(grant);
        }
        assert!(grants.allows(&tool, target));
        assert!(!grants.allows(&tool, other));
    }
}
