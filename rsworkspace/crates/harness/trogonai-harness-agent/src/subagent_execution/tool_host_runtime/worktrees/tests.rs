use super::*;

#[test]
fn a_profile_s_agent_home_puts_child_worktrees_in_its_worktrees_dir() {
    let profile = trogonai_harness_types::Profile::at("/home/ada/.trogonai-agent");
    let home = agent_home_for(&profile).expect("an absolute profile root");
    let project = worktree::ProjectKey::from_common_dir(std::path::Path::new("/repo/.git"));
    let child = WorktreeChildId::new("child-1").expect("a child id");
    let path = home.worktree_path(&project, &child);
    assert!(path.starts_with(profile.worktrees_dir()));
}
