use futures_executor::block_on;
use trogonai_harness_host::MapEnvironment;
use trogonai_harness_host::memory::MemoryFileSystem;

use super::*;

fn stated(directories: &[&str]) -> SkillSymlinkAuthorities {
    SkillSymlinkAuthorities::parse(&serde_json::json!(directories)).expect("absolute directories")
}

#[test]
fn external_symlink_authorities_parses_colon_separated_absolute_paths() {
    let environment = MapEnvironment::new().with(
        SYMLINK_AUTHORITIES_VAR,
        "/nix/store:/opt/skills: relative :/bad/../path",
    );

    let authorities = external_symlink_authorities(&environment);

    assert_eq!(authorities.len(), 2);
    assert_eq!(authorities[0], Path::new("/nix/store"));
    assert_eq!(authorities[1], Path::new("/opt/skills"));
}

#[test]
fn external_symlink_authorities_returns_empty_when_unset() {
    let environment = MapEnvironment::new();

    assert!(external_symlink_authorities(&environment).is_empty());
}

#[test]
fn a_path_outside_the_workspace_root_may_still_be_inside_an_external_authority() {
    let environment = MapEnvironment::new().with(SYMLINK_AUTHORITIES_VAR, "/external-store");
    let authorities = block_on(SymlinkAuthorities::resolve(
        &MemoryFileSystem::new(),
        None,
        &environment,
    ));

    assert!(canonical_path_has_read_authority(
        &authorities,
        Path::new("/work"),
        Path::new("/external-store/linked-skill"),
    ));
}

#[test]
fn a_path_outside_every_authority_is_refused() {
    let authorities = SymlinkAuthorities::from_directories([PathBuf::from("/external-store")]);

    assert!(!canonical_path_has_read_authority(
        &authorities,
        Path::new("/work"),
        Path::new("/elsewhere/linked-skill"),
    ));
}

#[test]
fn stated_directories_are_resolved_through_links_and_joined_by_the_environment() {
    let files = MemoryFileSystem::new()
        .with_directory("/Volumes/store/skills")
        .with_link("/opt/skills", "/Volumes/store/skills");
    let environment = MapEnvironment::new().with(SYMLINK_AUTHORITIES_VAR, "/nix/store");

    let authorities = block_on(SymlinkAuthorities::resolve(
        &files,
        Some(&stated(&["/opt/skills", "/not/there/yet"])),
        &environment,
    ));

    assert_eq!(
        authorities.directories(),
        [
            PathBuf::from("/Volumes/store/skills"),
            PathBuf::from("/not/there/yet"),
            PathBuf::from("/nix/store"),
        ]
    );
    assert!(canonical_path_has_read_authority(
        &authorities,
        Path::new("/work"),
        Path::new("/Volumes/store/skills/review"),
    ));
}

#[test]
fn every_holder_of_a_shared_list_sees_the_value_it_was_last_given() {
    let shared = SharedSymlinkAuthorities::default();
    let held_by_a_tool = shared.clone();
    let stated = SymlinkAuthorities::from_directories([PathBuf::from("/external-store")]);

    shared.replace(stated.clone());
    assert_eq!(held_by_a_tool.current(), stated);

    shared.replace(SymlinkAuthorities::default());
    assert_eq!(held_by_a_tool.current(), SymlinkAuthorities::default());
    assert_eq!(SharedSymlinkAuthorities::from(stated.clone()).current(), stated);
}

#[test]
fn nothing_stated_and_nothing_in_the_environment_adds_nothing() {
    let authorities = block_on(SymlinkAuthorities::resolve(
        &MemoryFileSystem::new(),
        Some(&stated(&[])),
        &MapEnvironment::new(),
    ));

    assert_eq!(authorities, SymlinkAuthorities::default());
    assert!(!canonical_path_has_read_authority(
        &authorities,
        Path::new("/work"),
        Path::new("/external-store/linked-skill"),
    ));
}
