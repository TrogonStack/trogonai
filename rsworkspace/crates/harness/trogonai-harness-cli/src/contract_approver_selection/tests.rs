//! Unit tests for the `contract_approver_selection` module.

use trogonai_harness_host::env::MapEnvironment;

use super::*;

#[test]
fn nothing_selected_and_nothing_embedded_selects_no_approver() {
    assert!(load_with(&MapEnvironment::new(), None).unwrap().is_none());
}

#[test]
fn only_a_non_empty_variable_counts_as_the_operators_choice() {
    assert!(!named(&MapEnvironment::new()));
    assert!(!named(&MapEnvironment::new().with(VARIABLE, "  ")));
    assert!(named(&MapEnvironment::new().with(VARIABLE, "/policy.wasm")));
}

#[test]
fn a_named_component_that_is_not_there_fails_the_launch() {
    let environment = MapEnvironment::new().with(VARIABLE, "/nowhere/approver.wasm");
    assert!(load_with(&environment, None).unwrap_err().starts_with(VARIABLE));
}
