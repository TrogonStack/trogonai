use futures_executor::block_on;
use trogonai_harness_host::MapEnvironment;
use trogonai_harness_host::memory::MemoryFileSystem;

use super::*;

#[test]
fn a_workspace_root_written_with_a_trailing_separator_names_the_same_directory() {
    let paths = ConfigPaths::without_home("/work/repo/").expect("a workspace root");

    assert_eq!(paths.workspace_root(), Path::new("/work/repo"));
    assert_eq!(paths.workspace_settings(), Path::new("/work/repo/.trogonai-agent.json"));
}

#[test]
fn a_workspace_root_that_is_only_separators_is_the_root_directory() {
    let paths = ConfigPaths::without_home("///").expect("a workspace root");

    assert_eq!(paths.workspace_root(), Path::new("/"));
    assert_eq!(paths.workspace_settings(), Path::new("/.trogonai-agent.json"));
}

#[test]
fn a_workspace_root_with_nothing_in_it_is_not_a_workspace() {
    assert_eq!(ConfigPaths::without_home(""), Err(PathsError::InvalidWorkspaceRoot));
}

#[test]
fn settings_a_person_edits_are_looked_for_inside_their_own_profile() {
    let paths = ConfigPaths::in_home("/home/ada", "/work/repo").expect("a workspace root");

    assert_eq!(paths.home(), Some(Path::new("/home/ada")));
    assert_eq!(paths.profile_dir(), Some(Path::new("/home/ada/.trogonai-agent")));
    assert_eq!(
        paths.user_settings(),
        Some(PathBuf::from("/home/ada/.trogonai-agent/settings.json"))
    );
    assert_eq!(
        paths.sessions_dir(),
        Some(PathBuf::from("/home/ada/.trogonai-agent/sessions"))
    );
}

#[test]
fn a_machine_that_names_no_home_still_names_the_workspace_file() {
    let paths = ConfigPaths::discover(&MapEnvironment::new(), "/work/repo").expect("a workspace root");

    assert_eq!(paths.home(), None);
    assert_eq!(paths.user_settings(), None);
    assert_eq!(paths.sessions_dir(), None);
    assert_eq!(paths.workspace_settings(), Path::new("/work/repo/.trogonai-agent.json"));
}

#[test]
fn a_relative_home_names_no_profile_as_an_unset_one_does() {
    for home in ["", "relative/home"] {
        let environment = MapEnvironment::new().with("HOME", home);

        let paths = ConfigPaths::discover(&environment, "/work/repo").expect("a workspace root");

        assert_eq!(paths.home(), None, "HOME={home:?} is not a profile home");
        assert_eq!(paths.user_settings(), None);
        assert_eq!(paths.sessions_dir(), None);
        assert_eq!(user_settings_path(&environment), None);
    }
}

#[test]
fn the_home_the_environment_names_is_the_home_the_profile_is_under() {
    let environment = MapEnvironment::new().with("HOME", "/home/ada");

    let paths = ConfigPaths::discover(&environment, "/work/repo").expect("a workspace root");

    assert_eq!(paths.profile_dir(), Some(Path::new("/home/ada/.trogonai-agent")));
    assert_eq!(
        user_settings_path(&environment),
        Some(PathBuf::from("/home/ada/.trogonai-agent/settings.json"))
    );
}

#[test]
fn a_run_makes_the_directories_it_will_save_into_before_it_needs_them() {
    let files = MemoryFileSystem::new();
    let paths = ConfigPaths::in_home("/home/ada", "/work/repo").expect("a workspace root");

    block_on(paths.ensure_state_layout(&files)).expect("the layout is made");

    assert!(
        block_on(files.metadata(Path::new("/home/ada/.trogonai-agent")))
            .expect("the profile directory")
            .is_dir
    );
    assert!(
        block_on(files.metadata(Path::new("/home/ada/.trogonai-agent/sessions")))
            .expect("the sessions directory")
            .is_dir
    );
}

#[test]
fn a_machine_with_no_home_has_no_layout_to_make_and_does_not_fail() {
    let files = MemoryFileSystem::new();
    let paths = ConfigPaths::without_home("/work/repo").expect("a workspace root");

    block_on(paths.ensure_state_layout(&files)).expect("nothing to make");
}
