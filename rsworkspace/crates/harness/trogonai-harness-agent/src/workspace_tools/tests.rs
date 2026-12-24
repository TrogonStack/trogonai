use super::*;

#[test]
fn a_child_rooted_elsewhere_with_no_way_to_rebind_its_tools_gets_none() {
    let refused = registry_for_root(
        &Registry::new(),
        Path::new("/projects/repo"),
        Path::new("/home/ada/.trogonai-agent/worktrees/repo-1/child"),
        None,
    );
    assert!(refused.is_err());
}

#[test]
fn a_child_working_where_the_launch_does_keeps_the_launch_s_tools() {
    let registry = trogonai_harness_tools::builtin_registry("/nonexistent/skills");
    let kept = registry_for_root(
        &registry,
        Path::new("/projects/repo"),
        Path::new("/projects/repo"),
        None,
    )
    .expect("nothing to rebind");
    assert_eq!(kept.names().collect::<Vec<_>>(), registry.names().collect::<Vec<_>>());
}
