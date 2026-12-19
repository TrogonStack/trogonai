use super::*;

const WORKSPACE: [RootSpec<'static>; 2] = [
    RootSpec::new(SkillSource::WorkspaceShared, ".trogonai-agent/skills"),
    RootSpec::new(SkillSource::WorkspaceClaude, ".claude/skills"),
];
const GLOBAL: [RootSpec<'static>; 1] = [RootSpec::new(SkillSource::GlobalAgents, ".agents/skills")];

fn policy() -> RootPolicy<'static> {
    RootPolicy {
        workspace_roots: &WORKSPACE,
        managed_root_source: Some(SkillSource::GlobalTrogonai),
        global_roots: &GLOBAL,
    }
}

fn paths(roots: &[SkillRoot]) -> Vec<&str> {
    roots
        .iter()
        .map(|root| root.path.to_str().expect("test paths are text"))
        .collect()
}

#[test]
fn a_workspace_contributes_every_convention_at_every_level() {
    let roots = visible_skill_roots(
        Some(Path::new("/home/dev/work/app")),
        Some(Path::new("/home/dev")),
        Path::new("/opt/trogonai/skills"),
        &RootPolicy {
            workspace_roots: &WORKSPACE,
            managed_root_source: None,
            global_roots: &[],
        },
    );

    assert_eq!(
        paths(&roots),
        [
            "/home/dev/work/app/.trogonai-agent/skills",
            "/home/dev/work/app/.claude/skills",
            "/home/dev/work/.trogonai-agent/skills",
            "/home/dev/work/.claude/skills",
        ]
    );
}

#[test]
fn the_walk_stops_where_the_project_stops() {
    let roots = visible_skill_roots(
        Some(Path::new("/home/dev/work")),
        Some(Path::new("/home/dev")),
        Path::new("/opt/trogonai/skills"),
        &RootPolicy {
            workspace_roots: &WORKSPACE,
            managed_root_source: None,
            global_roots: &[],
        },
    );

    assert!(!paths(&roots).iter().any(|path| path.starts_with("/home/dev/.")));
}

#[test]
fn a_workspace_outside_any_home_climbs_to_the_filesystem_root() {
    let roots = visible_skill_roots(
        Some(Path::new("/srv/app")),
        None,
        Path::new("/opt/trogonai/skills"),
        &RootPolicy {
            workspace_roots: &[RootSpec::new(SkillSource::WorkspaceShared, ".trogonai-agent/skills")],
            managed_root_source: None,
            global_roots: &[],
        },
    );

    assert_eq!(
        paths(&roots),
        [
            "/srv/app/.trogonai-agent/skills",
            "/srv/.trogonai-agent/skills",
            "/.trogonai-agent/skills"
        ]
    );
}

#[test]
fn a_workspace_root_may_be_read_only_within_the_level_that_named_it() {
    let roots = visible_skill_roots(
        Some(Path::new("/home/dev/work/app")),
        Some(Path::new("/home/dev")),
        Path::new("/opt/trogonai/skills"),
        &RootPolicy {
            workspace_roots: &[RootSpec::new(SkillSource::WorkspaceShared, ".trogonai-agent/skills")],
            managed_root_source: None,
            global_roots: &[],
        },
    );

    assert_eq!(
        roots[0].read_authority.as_deref(),
        Some(Path::new("/home/dev/work/app"))
    );
    assert_eq!(roots[1].read_authority.as_deref(), Some(Path::new("/home/dev/work")));
}

#[test]
fn what_the_product_installed_follows_no_link_at_all() {
    let roots = visible_skill_roots(None, None, Path::new("/opt/trogonai/skills"), &policy());

    assert_eq!(paths(&roots), ["/opt/trogonai/skills"]);
    assert_eq!(roots[0].source, SkillSource::GlobalTrogonai);
    assert_eq!(roots[0].read_authority, None);
}

#[test]
fn a_policy_that_installs_nothing_names_no_install_directory() {
    let roots = visible_skill_roots(
        None,
        None,
        Path::new("/opt/trogonai/skills"),
        &RootPolicy {
            workspace_roots: &[],
            managed_root_source: None,
            global_roots: &[],
        },
    );

    assert!(roots.is_empty());
}

#[test]
fn a_home_directory_contributes_its_own_conventions_last() {
    let roots = visible_skill_roots(
        Some(Path::new("/home/dev/work")),
        Some(Path::new("/home/dev")),
        Path::new("/opt/trogonai/skills"),
        &policy(),
    );

    assert_eq!(paths(&roots).last(), Some(&"/home/dev/.agents/skills"));
    assert_eq!(
        roots.last().and_then(|root| root.read_authority.as_deref()),
        Some(Path::new("/home/dev"))
    );
}

#[test]
fn a_directory_named_twice_keeps_the_first_meaning_it_was_given() {
    let roots = visible_skill_roots(
        Some(Path::new("/home/dev/work")),
        Some(Path::new("/home/dev")),
        Path::new("/home/dev/work/.trogonai-agent/skills"),
        &RootPolicy {
            workspace_roots: &[RootSpec::new(SkillSource::WorkspaceShared, ".trogonai-agent/skills")],
            managed_root_source: Some(SkillSource::GlobalTrogonai),
            global_roots: &[],
        },
    );

    assert_eq!(paths(&roots), ["/home/dev/work/.trogonai-agent/skills"]);
    assert_eq!(roots[0].source, SkillSource::WorkspaceShared);
    assert_eq!(roots[0].read_authority.as_deref(), Some(Path::new("/home/dev/work")));
}

#[test]
fn a_session_with_no_workspace_and_no_home_still_reads_what_was_installed() {
    let roots = visible_skill_roots(None, None, Path::new("/opt/trogonai/skills"), &policy());

    assert_eq!(paths(&roots), ["/opt/trogonai/skills"]);
}

#[test]
fn only_a_skill_directly_under_a_workspace_root_is_a_loader_read_skill_file() {
    let source = |path: &str| workspace_skill_file_source(Path::new(path));
    assert_eq!(
        source(".agents/skills/release/SKILL.md"),
        Some(SkillSource::WorkspaceAgents)
    );
    assert_eq!(source("skills/release/SKILL.md"), Some(SkillSource::WorkspaceShared));
    // Deeper than `<root>/<skill>/`, beside a root, outside any root, or not
    // the skill file: the loader never opens these.
    assert_eq!(source(".agents/skills/release/nested/SKILL.md"), None);
    assert_eq!(source(".agents/skills/SKILL.md"), None);
    assert_eq!(source("docs/release/SKILL.md"), None);
    assert_eq!(source("crates/a/skills/release/SKILL.md"), None);
    assert_eq!(source(".agents/skills/release/README.md"), None);
    assert_eq!(source("SKILL.md"), None);
}
