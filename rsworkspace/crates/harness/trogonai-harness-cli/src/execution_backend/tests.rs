//! Unit tests for the `execution_backend` module.

use super::*;
use trogonai_harness_host::MapEnvironment;

#[test]
fn direct_execution_is_the_default_and_unknown_backends_fail_closed() {
    assert_eq!(
        Selection::read(&MapEnvironment::default()).expect("default"),
        Selection::Direct
    );
    let environment = MapEnvironment::new().with(BACKEND_VARIABLE, "dockre");
    assert!(Selection::read(&environment).is_err());
}

#[test]
fn egress_policy_requires_docker_before_any_surface_is_selected() {
    let environment = MapEnvironment::new().with("TROGONAI_AGENT_EGRESS_POLICY", "policy.json");
    assert!(Selection::read(&environment).is_err());
    let direct = environment.clone().with(BACKEND_VARIABLE, "direct");
    assert!(Selection::read(&direct).is_err());
    let docker = environment.with(BACKEND_VARIABLE, "docker");
    assert_eq!(Selection::read(&docker).expect("Docker policy"), Selection::Docker);
}

#[test]
fn docker_cannot_enter_a_surface_with_native_foreground_or_background_execution() {
    for command in ["tui", "acp", "terminal", "--foreground-session", ""] {
        assert!(admit_surface(Selection::Docker, &[command.into()]).is_err());
    }
    assert!(admit_surface(Selection::Docker, &["ask".into()]).is_ok());
    assert!(admit_surface(Selection::Direct, &["tui".into()]).is_ok());
}
