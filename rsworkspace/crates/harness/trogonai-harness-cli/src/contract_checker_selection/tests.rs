//! Unit tests for the `contract_checker_selection` module.

use trogonai_harness_host::env::MapEnvironment;

use super::*;

#[test]
fn nothing_selected_and_nothing_embedded_selects_no_checker() {
    assert!(load_with(&MapEnvironment::new(), None).unwrap().is_none());
    let blank = MapEnvironment::new().with(VARIABLE, "  ");
    assert!(load_with(&blank, None).unwrap().is_none());
}

#[test]
fn pass_env_names_are_read_from_a_comma_separated_list() {
    assert_eq!(pass_env(&MapEnvironment::new()), Ok(Vec::new()));
    let environment = MapEnvironment::new().with(PASS_ENV_VARIABLE, " RUSTUP_HOME, CARGO_HOME,,RUSTUP_HOME,_x1 ");
    assert_eq!(
        pass_env(&environment),
        Ok(vec![
            "RUSTUP_HOME".to_owned(),
            "CARGO_HOME".to_owned(),
            "_x1".to_owned()
        ])
    );
}

#[test]
fn a_credential_like_name_is_refused_at_launch() {
    for name in ["OPENROUTER_API_KEY", "github_token", "DB_PASSWORD", "NPM_AUTH"] {
        let environment = MapEnvironment::new().with(PASS_ENV_VARIABLE, format!("RUSTUP_HOME,{name}"));
        let error = pass_env(&environment).unwrap_err();
        assert!(error.contains(name) && error.contains("credential"), "{error}");
    }
}

#[test]
fn a_malformed_name_is_refused_at_launch() {
    for name in ["1ABC", "A-B", "A=B", "A B"] {
        let environment = MapEnvironment::new().with(PASS_ENV_VARIABLE, name);
        assert!(pass_env(&environment).is_err(), "{name}");
    }
}

#[test]
fn a_named_component_that_is_not_there_fails_the_launch() {
    let environment = MapEnvironment::new().with(VARIABLE, "/nowhere/checker.wasm");
    let error = load_with(&environment, None).unwrap_err();
    assert!(error.starts_with(VARIABLE), "{error}");
}

/// A release carries its contract checker precompiled for the engine every component shares,
/// so a launch loads it without compiling.
#[cfg(all(trogonai_embedded_contract_checker, trogonai_embedded_precompiled_tool_components))]
#[test]
fn a_release_carries_the_checker_precompiled() {
    let engine = wasmtime::Engine::new(&trogonai_harness_host_native::component_engine_config()).expect("engine");
    assert!(EMBEDDED.expect("embedded").load_precompiled(&engine).is_some());
}
