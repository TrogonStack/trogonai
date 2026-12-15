//! Hook activation, failure isolation, and basic diagnostic contract tests.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use trogonai_harness_wasmtime_host::{
    BOUNDARY_INVENTORY, Boundary, BoundarySupport, ComponentRole, ContractPackage, ContractVersion, HookEvent,
    HookFailure, HookFailureAction, hook_failure_action, validate_role_registration,
};

const HOOK: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../../wit/deps/trogonstack-trogonai-hook-0.3.0/hook.wit"
));
const HOOK_TYPES: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../../wit/deps/trogonstack-trogonai-hook-0.3.0/types.wit"
));
const HOOK_WORLDS: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../../wit/deps/trogonstack-trogonai-hook-0.3.0/worlds.wit"
));
const EMBED_WORLDS: &str = include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../../wit/worlds.wit"));

#[test]
fn hook_components_advertise_their_events_before_activation() {
    assert!(HOOK_TYPES.contains("record registration"));
    assert!(HOOK_TYPES.contains("events: list<hook-event>"));
    assert!(HOOK.contains("describe: func() -> registration"));
}

#[test]
fn every_component_failure_denies_a_guarded_tool_effect() {
    for failure in [
        HookFailure::Returned,
        HookFailure::Trap,
        HookFailure::Timeout,
        HookFailure::Cancelled,
        HookFailure::InvalidOutput,
    ] {
        assert_eq!(
            hook_failure_action(HookEvent::PreToolUse, failure),
            HookFailureAction::DenyEffect
        );
    }
}

#[test]
fn non_guard_failures_do_not_suppress_later_handlers() {
    for event in [
        HookEvent::Stop,
        HookEvent::PostTurnEnd,
        HookEvent::AttentionRequired,
        HookEvent::TurnStart,
        HookEvent::SessionStart,
        HookEvent::SessionEnd,
        HookEvent::PrepareRequest,
    ] {
        for failure in [
            HookFailure::Returned,
            HookFailure::Trap,
            HookFailure::Timeout,
            HookFailure::Cancelled,
            HookFailure::InvalidOutput,
        ] {
            assert_eq!(hook_failure_action(event, failure), HookFailureAction::SkipHandler);
        }
    }
}

#[test]
fn pure_hook_role_has_a_production_adapter() {
    assert_eq!(
        validate_role_registration(ComponentRole::Hook, ContractPackage::Hook, ContractVersion::V0_3_0),
        Ok(())
    );
    // A guest built against an older contract lacks exports this host calls,
    // so its version is refused before anything is linked.
    for older in [
        ContractVersion::V0_1_0,
        ContractVersion {
            major: 0,
            minor: 2,
            patch: 0,
        },
    ] {
        assert_eq!(
            validate_role_registration(ComponentRole::Hook, ContractPackage::Hook, older),
            Err(trogonai_harness_wasmtime_host::RegistrationError::IncompatibleVersion)
        );
    }
    assert!(HOOK_WORLDS.contains("pure-hook"));
    // The one world that adds an import adds only the pane-bound channel.
    assert!(HOOK_WORLDS.contains("world status-hook {\n  import multiplexer;\n  export hook;\n}"));
    assert!(HOOK_WORLDS.contains("serialize calls to each"));
}

#[test]
fn basic_diagnostics_use_the_active_host_owned_stderr_boundary() {
    let diagnostics = BOUNDARY_INVENTORY
        .iter()
        .find(|entry| entry.boundary == Boundary::TraceDiagnostics)
        .expect("trace diagnostics ownership");
    assert_eq!(diagnostics.support, BoundarySupport::Active);
    assert!(EMBED_WORLDS.contains("import wasi:cli/stderr@0.3.0"));
    assert!(!EMBED_WORLDS.contains("interface diagnostics"));
}
