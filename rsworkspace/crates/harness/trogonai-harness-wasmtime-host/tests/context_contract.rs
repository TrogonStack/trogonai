//! Instruction policy and reconstruction contract regression tests.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

const CONTEXT: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../../wit/deps/trogonstack-trogonai-context-0.2.0/workspace-context.wit"
));
const WORLDS: &str = include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../../wit/worlds.wit"));

#[test]
fn instruction_filename_and_root_policy_stay_host_owned() {
    assert!(CONTEXT.contains("filename-order: list<string>"));
    assert!(CONTEXT.contains("current policy contains only"));
    assert!(CONTEXT.contains("No operation accepts a native root"));
    assert!(CONTEXT.contains("open-instructions: async func()"));
    assert!(!CONTEXT.contains("open-instructions: async func(filename"));
}

#[test]
fn initial_and_targeted_selection_share_an_acknowledged_delivery_ledger() {
    assert!(CONTEXT.contains("based-on: revision"));
    assert!(CONTEXT.contains("gather-initial: async func("));
    assert!(CONTEXT.contains("select-for-targets: async func("));
    assert!(CONTEXT.contains("acknowledge: func() -> result<revision, context-error>"));
    assert!(CONTEXT.contains("Initial selection must be acknowledged"));
}

#[test]
fn resume_reconstructs_context_instead_of_persisting_resource_handles() {
    assert!(CONTEXT.contains("Resume reconstructs a new"));
    assert!(CONTEXT.contains("instead of persisting WIT handles"));
    assert!(CONTEXT.contains("context-error"));
    assert!(CONTEXT.contains("conflict"));
}

#[test]
fn core_and_terminal_import_the_same_host_context_service() {
    for world in ["core", "terminal"] {
        let (_, declarations) = WORLDS.split_once(&format!("world {world} {{")).expect("guest world");
        let (body, _) = declarations.split_once('}').expect("closed world");
        assert!(
            body.lines()
                .any(|line| line.trim() == "import trogonstack:trogonai-context/workspace-context@0.2.0;"),
            "{world} must use the host context service"
        );
    }
}
