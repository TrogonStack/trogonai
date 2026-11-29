use super::*;
use crate::MapEnvironment;

#[test]
fn selection_never_changes_the_home_answer() {
    let environment = MapEnvironment::new()
        .with("HOME", "/home/ada")
        .with("TROGONAI_AGENT_HOME", "/profiles/work");
    assert_eq!(profile_home(&environment).unwrap().as_str(), "/home/ada");
    assert_eq!(
        selected_profile(&environment).unwrap().unwrap().root(),
        std::path::Path::new("/profiles/work")
    );
    assert_eq!(
        selected_profile(&MapEnvironment::new().with("TROGONAI_AGENT_HOME", "/profiles/work"))
            .unwrap()
            .unwrap()
            .root(),
        std::path::Path::new("/profiles/work")
    );
}

#[test]
fn invalid_explicit_selection_never_uses_the_default() {
    for value in [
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
            .with("TROGONAI_AGENT_HOME", value);
        assert_eq!(
            selected_profile(&environment),
            Err(InvalidProfileRootError),
            "{value:?}"
        );
    }
    let environment = MapEnvironment::new()
        .with("HOME", "/home/ada")
        .with("TROGONAI_AGENT_HOME", "");
    assert_eq!(
        selected_profile(&environment).unwrap(),
        Some(Profile::in_home("/home/ada"))
    );
}
#[test]
fn an_opaque_explicit_selection_does_not_look_unset() {
    struct Opaque;
    impl Environment for Opaque {
        fn var(&self, name: &str) -> Option<String> {
            (name == "HOME").then(|| "/home/ada".to_owned())
        }
        fn contains(&self, name: &str) -> bool {
            name == "TROGONAI_AGENT_HOME" || name == "HOME"
        }
    }
    assert_eq!(selected_profile(&Opaque), Err(InvalidProfileRootError));
}
