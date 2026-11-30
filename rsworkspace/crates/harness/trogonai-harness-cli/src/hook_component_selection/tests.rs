//! Unit tests for the `hook_component_selection` module.

use super::*;
use trogonai_harness_host::env::MapEnvironment;

fn environment(pairs: &[(&str, &str)]) -> MapEnvironment {
    pairs.iter().fold(MapEnvironment::new(), |environment, (key, value)| {
        environment.with(*key, *value)
    })
}

#[test]
fn nothing_is_loaded_unless_the_variable_names_a_component() {
    assert!(load(&environment(&[])).unwrap().is_none());
    assert!(load(&environment(&[(VARIABLE, "  ")])).unwrap().is_none());
}

#[test]
fn a_path_that_does_not_load_is_a_message_naming_the_variable() {
    let error = load(&environment(&[(VARIABLE, "/nonexistent/trogonai-hook.wasm")])).expect_err("nothing is there");
    assert!(error.starts_with(VARIABLE), "{error}");
}

const HERDR: [(&str, &str); 2] = [("HERDR_SOCKET_PATH", "/tmp/herdr.sock"), ("HERDR_PANE_ID", "w1:p1")];

#[test]
fn a_built_in_hook_starts_only_inside_a_herdr_pane() {
    let embedded = Some(&b"not a component, and never compiled here"[..]);
    assert!(load_with(&environment(&[]), embedded).unwrap().is_none());
    let started = load_with(&environment(&HERDR), embedded)
        .unwrap()
        .expect("a pane is named");
    started.shutdown();
    let mut opted_out = HERDR.to_vec();
    opted_out.push(("TROGONAI_AGENT_HERDR", "0"));
    assert!(load_with(&environment(&opted_out), embedded).unwrap().is_none());
    assert!(load_with(&environment(&HERDR), None).unwrap().is_none());
}

#[test]
fn the_variable_wins_over_the_built_in_hook() {
    let mut named = HERDR.to_vec();
    named.push((VARIABLE, "/nonexistent/trogonai-hook.wasm"));
    let error = load_with(&environment(&named), Some(&b"built in"[..]))
        .expect_err("the variable is honoured even when it names nothing");
    assert!(error.starts_with(VARIABLE), "{error}");
}

#[test]
fn the_pane_is_granted_only_when_the_environment_names_one() {
    assert!(grant(&environment(&[])).is_none());
    let named = [("HERDR_SOCKET_PATH", "/tmp/herdr.sock"), ("HERDR_PANE_ID", "w1:p1")];
    assert!(grant(&environment(&named)).is_some());
    let mut opted_out = named.to_vec();
    opted_out.push(("TROGONAI_AGENT_HERDR", "0"));
    assert!(grant(&environment(&opted_out)).is_none());
}
