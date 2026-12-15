//! Production admission tests for optional component roles.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::path::Path;

use trogonai_harness_wasmtime_host::{
    ComponentRole, ContractPackage, ContractVersion, RegistrationError, RoleLoadError, engine, load_role_component,
    supported_version,
};

const RUNNABLE_ROLES: [(ComponentRole, ContractPackage); 3] = [
    (ComponentRole::Provider, ContractPackage::Provider),
    (ComponentRole::Hook, ContractPackage::Hook),
    (ComponentRole::McpServer, ContractPackage::Mcp),
];

#[test]
fn production_loader_admits_supported_roles_before_file_access() {
    let engine = engine().expect("component engine");
    let absent = Path::new("this-role-component-does-not-exist.wasm");

    for (role, package) in RUNNABLE_ROLES {
        assert!(matches!(
            load_role_component(
                &engine,
                absent,
                role,
                package,
                supported_version(package).expect("a runnable role has a version")
            ),
            Err(RoleLoadError::Component(_))
        ));
    }
}

#[test]
fn production_loader_admits_the_tool_role_before_reading_the_artifact() {
    let engine = engine().expect("component engine");
    let absent = Path::new("this-role-component-does-not-exist.wasm");

    assert!(matches!(
        load_role_component(
            &engine,
            absent,
            ComponentRole::Tool,
            ContractPackage::Tool,
            ContractVersion::V0_1_0
        ),
        Err(RoleLoadError::Component(_))
    ));
}

#[test]
fn production_loader_checks_role_package_before_activation() {
    let engine = engine().expect("component engine");

    assert!(matches!(
        load_role_component(
            &engine,
            "absent.wasm",
            ComponentRole::Tool,
            ContractPackage::Provider,
            ContractVersion::V0_1_0
        ),
        Err(RoleLoadError::Registration(RegistrationError::WrongPackage))
    ));
}

#[test]
fn production_loader_checks_version_before_activation() {
    let engine = engine().expect("component engine");

    assert!(matches!(
        load_role_component(
            &engine,
            "absent.wasm",
            ComponentRole::Provider,
            ContractPackage::Provider,
            ContractVersion {
                major: 0,
                minor: 2,
                patch: 0,
            }
        ),
        Err(RoleLoadError::Registration(RegistrationError::IncompatibleVersion))
    ));
}

#[test]
fn the_language_server_role_is_refused_until_this_runner_serves_its_process_policy() {
    let engine = engine().expect("component engine");

    assert!(matches!(
        load_role_component(
            &engine,
            "absent.wasm",
            ComponentRole::LanguageServer,
            ContractPackage::Lsp,
            ContractVersion::V0_1_0
        ),
        Err(RoleLoadError::Registration(RegistrationError::ContractOnly))
    ));
}
