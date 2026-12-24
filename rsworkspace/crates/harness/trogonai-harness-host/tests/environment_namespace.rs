//! Profile selection and child identity follow the application's namespace.

#![allow(clippy::expect_used)]

use std::collections::BTreeMap;
use std::path::Path;

use trogonai_harness_host::{
    AgentIdentity, Command, Environment, InvalidProfileRootError, MapEnvironment, ParentEnvironment, selected_profile,
};
use trogonai_harness_types::Profile;

#[test]
fn the_application_home_selects_an_explicit_profile_without_changing_home() {
    let environment = MapEnvironment::new()
        .with("HOME", "/home/ada")
        .with("TROGONAI_AGENT_HOME", "/profiles/work");

    assert_eq!(selected_profile(&environment), Ok(Some(Profile::at("/profiles/work"))));
    assert_eq!(environment.var("HOME").as_deref(), Some("/home/ada"));
    assert_eq!(
        selected_profile(&MapEnvironment::new().with("TROGONAI_AGENT_HOME", "/profiles/work")),
        Ok(Some(Profile::at("/profiles/work")))
    );
}

#[test]
fn a_retired_home_binding_does_not_select_a_profile() {
    let environment = MapEnvironment::new()
        .with("HOME", "/home/ada")
        .with("TROGONAI_HOME", "/profiles/retired");

    assert_eq!(selected_profile(&environment), Ok(Some(Profile::in_home("/home/ada"))));
}

#[test]
fn the_application_home_wins_when_a_retired_binding_is_also_present() {
    let environment = MapEnvironment::new()
        .with("HOME", "/home/ada")
        .with("TROGONAI_AGENT_HOME", "/profiles/work")
        .with("TROGONAI_HOME", "/profiles/retired");

    assert_eq!(selected_profile(&environment), Ok(Some(Profile::at("/profiles/work"))));
}

#[test]
fn an_invalid_application_home_fails_instead_of_selecting_the_default() {
    for root in [
        "relative",
        "/",
        "///",
        "/home/ada/",
        "/safe/../other",
        "/safe/./other",
        "/safe/\nother",
    ] {
        let environment = MapEnvironment::new()
            .with("HOME", "/home/ada")
            .with("TROGONAI_AGENT_HOME", root);

        assert_eq!(
            selected_profile(&environment),
            Err(InvalidProfileRootError),
            "invalid explicit root: {root:?}"
        );
    }
}

#[test]
fn an_opaque_application_home_fails_instead_of_looking_unset() {
    struct OpaqueProfileRoot;

    impl Environment for OpaqueProfileRoot {
        fn var(&self, name: &str) -> Option<String> {
            (name == "HOME").then(|| "/home/ada".to_owned())
        }

        fn contains(&self, name: &str) -> bool {
            matches!(name, "HOME" | "TROGONAI_AGENT_HOME")
        }
    }

    assert_eq!(selected_profile(&OpaqueProfileRoot), Err(InvalidProfileRootError));
}

#[test]
fn default_profile_paths_use_the_application_directory() {
    let profile = selected_profile(&MapEnvironment::new().with("HOME", "/home/ada"))
        .expect("the default profile is valid")
        .expect("HOME selects a profile");

    assert_eq!(profile.root(), Path::new("/home/ada/.trogonai-agent"));
    assert_eq!(profile.settings(), Path::new("/home/ada/.trogonai-agent/settings.json"));
    assert_eq!(profile.sessions_dir(), Path::new("/home/ada/.trogonai-agent/sessions"));
}

#[test]
fn child_announcement_uses_the_executable_identity_without_broadening_its_environment() {
    let supplied = BTreeMap::from([
        ("AI_AGENT".to_owned(), "another-agent".to_owned()),
        ("LANG".to_owned(), "C".to_owned()),
    ]);
    let mut command = Command::new("env").with_only(supplied.clone());

    AgentIdentity::TROGONAI.announce_to(&mut command);

    assert_eq!(command.parent_environment, ParentEnvironment::Cleared);
    assert_eq!(command.env.get("LANG").map(String::as_str), Some("C"));
    assert_eq!(supplied.get("AI_AGENT").map(String::as_str), Some("another-agent"));
    assert_eq!(command.env.get("AI_AGENT").map(String::as_str), Some("trogonai-agent"));
    assert_eq!(
        AgentIdentity::TROGONAI.export_statement(),
        "export AI_AGENT=trogonai-agent; "
    );
}
